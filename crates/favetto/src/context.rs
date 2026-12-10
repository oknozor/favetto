//! Daemon-side discovery for the GPUI composer's `@` file and `/skills`
//! pickers.
//!
//! The checkout lives on the daemon, so both pickers resolve a Favetto-local
//! session id to its persisted cwd here rather than trusting a client path.
//! Discovery is deliberately bounded: files are capped, symlinks are never
//! followed, and skill sources stop six levels down. Missing global sources are
//! normal; a source that exists but cannot be read is reported so the client can
//! explain an incomplete picker.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use favetto_core::rpc::ContextSkill;
use parking_lot::Mutex;

/// The maximum number of paths returned in one file snapshot. A huge monorepo
/// cannot stall the composer; clients filter this snapshot in memory.
pub const FILE_LIMIT: usize = 20_000;

/// How many directory levels below a skill source are searched.
pub const SKILL_DEPTH: usize = 6;

/// Directory names that are never mentioned or scanned, even when tracked.
const SKIP_DIRS: [&str; 3] = [".git", "target", "node_modules"];

/// A built context snapshot, cached per Favetto-local session id.
#[derive(Clone, Debug, Default)]
pub struct ContextSnapshot {
    /// The session checkout the snapshot was built from.
    pub cwd: PathBuf,
    /// Repo-relative mentionable file paths.
    pub files: Vec<String>,
    /// Whether the file list hit [`FILE_LIMIT`].
    pub files_truncated: bool,
    /// Discovered skills, sorted by id.
    pub skills: Vec<ContextSkill>,
    /// Sources that existed but could not be read.
    pub unavailable_sources: Vec<String>,
}

impl ContextSnapshot {
    /// Discover files and skills for one checkout. `home` supplies the global
    /// skill locations; tests pass a scratch home for determinism.
    pub fn build(cwd: &Path, home: Option<&Path>) -> Self {
        let (files, files_truncated) = discover_files(cwd, FILE_LIMIT);
        let (skills, unavailable_sources) = discover_skills(cwd, home);
        Self {
            cwd: cwd.to_path_buf(),
            files,
            files_truncated,
            skills,
            unavailable_sources,
        }
    }
}

/// In-memory snapshot cache keyed by Favetto-local session id.
#[derive(Default)]
pub struct ContextCache {
    snapshots: Mutex<HashMap<String, Arc<ContextSnapshot>>>,
}

impl ContextCache {
    /// The cached snapshot for `session_id`, if discovery already ran.
    pub fn get(&self, session_id: &str) -> Option<Arc<ContextSnapshot>> {
        self.snapshots.lock().get(session_id).cloned()
    }

    /// Store a completed snapshot.
    pub fn insert(&self, session_id: String, snapshot: Arc<ContextSnapshot>) {
        self.snapshots.lock().insert(session_id, snapshot);
    }

    /// Drop one session's snapshot (for example when it closes).
    #[allow(dead_code)] // Available to lifecycle hooks without widening the RPC surface.
    pub fn invalidate(&self, session_id: &str) {
        self.snapshots.lock().remove(session_id);
    }
}

/// List the checkout's mentionable files, capped at `limit`.
///
/// A git checkout uses `git ls-files --cached --others --exclude-standard`, so
/// tracked and untracked-but-not-ignored files are included and `.gitignore` is
/// respected. Outside a git checkout a bounded directory walk is used.
pub fn discover_files(cwd: &Path, limit: usize) -> (Vec<String>, bool) {
    if !cwd.is_dir() {
        return (Vec::new(), false);
    }
    let mut files = git_files(cwd).unwrap_or_else(|| walk_files(cwd));

    files.retain(|path| file_allowed(path));
    files.sort();
    files.dedup();

    let truncated = files.len() > limit;
    files.truncate(limit);
    (files, truncated)
}

/// Run `git ls-files` for `cwd`, returning `None` when git or the repository is
/// unavailable so the caller can fall back to a directory walk.
fn git_files(cwd: &Path) -> Option<Vec<String>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(
        output
            .stdout
            .split(|byte| *byte == 0)
            .filter(|path| !path.is_empty())
            .map(|path| String::from_utf8_lossy(path).into_owned())
            .collect(),
    )
}

/// A bounded recursive walk used outside git checkouts.
fn walk_files(root: &Path) -> Vec<String> {
    const MAX_DEPTH: usize = 64;
    let mut files = Vec::new();
    let mut pending = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = pending.pop() {
        if depth > MAX_DEPTH {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            // Never follow a symlink out of the checkout.
            if file_type.is_symlink() {
                continue;
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if file_type.is_dir() {
                if SKIP_DIRS.contains(&name.as_ref()) {
                    continue;
                }
                pending.push((entry.path(), depth + 1));
            } else if file_type.is_file() {
                let path = entry.path();
                let Ok(relative) = path.strip_prefix(root) else {
                    continue;
                };
                files.push(relative_path(relative));
            }
        }
    }
    files
}

/// Whether a repo-relative file path is safe and not in a skipped directory.
fn file_allowed(path: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    let mut components = Path::new(path).components();
    let mut saw_normal = false;
    for component in &mut components {
        match component {
            Component::Normal(name) => {
                saw_normal = true;
                if SKIP_DIRS.contains(&name.to_string_lossy().as_ref()) {
                    return false;
                }
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return false,
        }
    }
    saw_normal
}

/// Render a path with `/` separators, independent of the host.
fn relative_path(path: &Path) -> String {
    path.components()
        .filter_map(|component| match component {
            Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// Discover agent skills from the project and daemon-host global scopes.
///
/// Sources are visited from lowest to highest precedence, so a later source
/// wins when two skills share an id. Project scopes always outrank global ones,
/// and `.opencode` outranks the other project agent directories.
pub fn discover_skills(cwd: &Path, home: Option<&Path>) -> (Vec<ContextSkill>, Vec<String>) {
    let mut skills: BTreeMap<String, ContextSkill> = BTreeMap::new();
    let mut unavailable = Vec::new();

    for source in skill_sources(cwd, home) {
        if !source.path.is_dir() {
            continue;
        }
        let mut found = Vec::new();
        scan_skill_source(
            &source,
            &source.path,
            &source.path,
            0,
            &mut found,
            &mut unavailable,
        );
        for skill in found {
            skills.insert(skill.id.clone(), skill);
        }
    }

    unavailable.sort();
    unavailable.dedup();
    (skills.into_values().collect(), unavailable)
}

/// One skill directory to scan and the scope it belongs to.
#[derive(Clone, Debug)]
struct SkillSource {
    path: PathBuf,
    label: String,
    scope: &'static str,
}

/// All sources in low → high precedence order.
fn skill_sources(cwd: &Path, home: Option<&Path>) -> Vec<SkillSource> {
    let mut sources = Vec::new();
    if let Some(home) = home {
        for (dir, label) in [
            (".agents/skills", "~/.agents/skills"),
            (".claude/skills", "~/.claude/skills"),
            (".config/opencode/skills", "~/.config/opencode/skills"),
        ] {
            sources.push(SkillSource {
                path: home.join(dir),
                label: label.to_string(),
                scope: "global",
            });
        }
    }
    for dir in [
        "skills",
        ".agents/skills",
        ".claude/skills",
        ".opencode/skills",
    ] {
        sources.push(SkillSource {
            path: cwd.join(dir),
            label: dir.to_string(),
            scope: "project",
        });
    }
    sources
}

/// Scan one source directory. A directory with `SKILL.md` is a leaf; other
/// directories recurse until [`SKILL_DEPTH`].
fn scan_skill_source(
    source: &SkillSource,
    root: &Path,
    dir: &Path,
    depth: usize,
    found: &mut Vec<ContextSkill>,
    unavailable: &mut Vec<String>,
) {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => {
            if error.kind() != std::io::ErrorKind::NotFound {
                unavailable.push(source.label.clone());
            }
            return;
        }
    };

    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|entry| entry.file_name());

    for entry in entries {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') || SKIP_DIRS.contains(&name.as_ref()) {
            continue;
        }
        if file_type.is_dir() {
            // A directory at the cap is below the source by six levels; do not
            // look for skills beneath it.
            if depth >= SKILL_DEPTH {
                continue;
            }
            let skill_file = entry.path().join("SKILL.md");
            if skill_file.is_file() {
                let id = relative_skill_id(root, source, &entry.path());
                if let Some(skill) = read_skill(&entry.path(), &skill_file, source, &id) {
                    found.push(skill);
                }
                // Do not descend into a skill's own references/assets.
            } else {
                scan_skill_source(source, root, &entry.path(), depth + 1, found, unavailable);
            }
        } else if file_type.is_file() && depth == 0 && name.ends_with(".md") && name != "SKILL.md" {
            let id = Path::new(name.as_ref())
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_default();
            if let Some(skill) = read_skill(root, &entry.path(), source, &id) {
                found.push(skill);
            }
        }
    }
}

/// The id for a nested `<name>/SKILL.md`: its path relative to the source.
fn relative_skill_id(root: &Path, source: &SkillSource, skill_dir: &Path) -> String {
    let relative = skill_dir.strip_prefix(root).unwrap_or(skill_dir);
    let id = relative_path(relative);
    if id.is_empty() {
        source
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    } else {
        id
    }
}

/// Parse one `SKILL.md` (or root-level `*.md`) into its picker row.
fn read_skill(
    source_root: &Path,
    file: &Path,
    source: &SkillSource,
    id: &str,
) -> Option<ContextSkill> {
    if id.is_empty() {
        return None;
    }
    let text = fs::read_to_string(file).ok()?;
    let (name, description) = parse_frontmatter(&text);
    Some(ContextSkill {
        id: id.to_string(),
        name: name.unwrap_or_else(|| id.to_string()),
        description,
        source: source_root.to_string_lossy().into_owned(),
        scope: source.scope.to_string(),
    })
}

/// Read `name` and `description` from a leading YAML frontmatter block.
///
/// Only the two display keys are needed at runtime. Plain, single-quoted and
/// double-quoted scalars plus simple `|`/`>` blocks are supported; unknown or
/// malformed fields are ignored rather than failing discovery.
fn parse_frontmatter(text: &str) -> (Option<String>, Option<String>) {
    let mut lines = text.lines().peekable();
    if lines.next().map(str::trim) != Some("---") {
        return (None, None);
    }

    let mut name = None;
    let mut description = None;
    while let Some(line) = lines.next() {
        if line.trim() == "---" {
            break;
        }
        if line.starts_with(char::is_whitespace) {
            continue;
        }
        let Some((key, raw_value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        if key != "name" && key != "description" {
            continue;
        }
        let raw_value = raw_value.trim();
        let value = if matches!(raw_value, "|" | "|-" | "|+" | ">" | ">-" | ">+") {
            let folded = raw_value.starts_with('>');
            let mut block = Vec::new();
            while let Some(next) = lines.peek() {
                if !next.starts_with(char::is_whitespace) {
                    break;
                }
                let next = lines.next().unwrap_or_default();
                block.push(next.trim().to_string());
            }
            if folded {
                block
                    .iter()
                    .filter(|line| !line.is_empty())
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(" ")
            } else {
                block.join("\n").trim().to_string()
            }
        } else {
            parse_scalar(raw_value)
        };
        let value = value.trim().to_string();
        if value.is_empty() {
            continue;
        }
        if key == "name" {
            name = Some(value);
        } else {
            description = Some(value);
        }
    }
    (name, description)
}

/// Decode a single-line YAML scalar without pulling in a full YAML parser.
fn parse_scalar(raw: &str) -> String {
    let raw = raw.trim();
    if raw.len() >= 2 && raw.starts_with('"') && raw.ends_with('"') {
        return serde_json::from_str::<String>(raw).unwrap_or_else(|_| {
            raw.get(1..raw.len() - 1)
                .map(str::to_string)
                .unwrap_or_default()
        });
    }
    if raw.len() >= 2 && raw.starts_with('\'') && raw.ends_with('\'') {
        return raw
            .get(1..raw.len() - 1)
            .unwrap_or_default()
            .replace("''", "'");
    }
    raw.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "favetto-context-{tag}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(path: &Path, text: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, text).unwrap();
    }

    #[test]
    fn root_level_markdown_and_nested_skill_md_are_discovered() {
        let dir = temp_dir("layouts");
        write(&dir.join("skills/root.md"), "---\nname: Root\n---\n");
        write(
            &dir.join("skills/nested/SKILL.md"),
            "---\nname: Nested\ndescription: A nested skill\n---\n",
        );

        let (skills, unavailable) = discover_skills(&dir, None);
        let ids: Vec<&str> = skills.iter().map(|skill| skill.id.as_str()).collect();
        assert_eq!(ids, vec!["nested", "root"]);
        assert_eq!(skills[0].name, "Nested");
        assert_eq!(skills[0].description.as_deref(), Some("A nested skill"));
        assert_eq!(skills[1].name, "Root");
        assert!(unavailable.is_empty());
    }

    #[test]
    fn a_directory_with_skill_md_is_not_recursed() {
        let dir = temp_dir("leaf");
        write(
            &dir.join("skills/outer/SKILL.md"),
            "---\nname: Outer\n---\n",
        );
        write(
            &dir.join("skills/outer/references/inner/SKILL.md"),
            "---\nname: Inner\n---\n",
        );

        let (skills, _) = discover_skills(&dir, None);
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].id, "outer");
    }

    #[test]
    fn hidden_and_node_modules_paths_are_skipped() {
        let dir = temp_dir("hidden");
        write(
            &dir.join("skills/visible/SKILL.md"),
            "---\nname: Visible\n---\n",
        );
        write(
            &dir.join("skills/.hidden/SKILL.md"),
            "---\nname: Hidden\n---\n",
        );
        write(
            &dir.join("skills/node_modules/pkg/SKILL.md"),
            "---\nname: Module\n---\n",
        );

        let (skills, _) = discover_skills(&dir, None);
        let ids: Vec<&str> = skills.iter().map(|skill| skill.id.as_str()).collect();
        assert_eq!(ids, vec!["visible"]);
    }

    #[test]
    fn discovery_stops_six_levels_below_a_source() {
        let dir = temp_dir("depth");
        let mut path = dir.join("skills");
        for level in 0..7 {
            path = path.join(format!("d{level}"));
        }
        write(&path.join("SKILL.md"), "---\nname: Deep\n---\n");

        let (skills, _) = discover_skills(&dir, None);
        assert!(
            skills.is_empty(),
            "a skill below the depth cap must not be discovered"
        );
    }

    #[test]
    fn frontmatter_name_and_description_are_optional() {
        let dir = temp_dir("frontmatter");
        write(
            &dir.join("skills/quoted/SKILL.md"),
            "---\nname: \"Quoted: name\"\ndescription: >\n  A folded\n  description\n---\n",
        );
        write(&dir.join("skills/plain/SKILL.md"), "No frontmatter here.\n");

        let (skills, _) = discover_skills(&dir, None);
        let quoted = skills.iter().find(|skill| skill.id == "quoted").unwrap();
        assert_eq!(quoted.name, "Quoted: name");
        assert_eq!(quoted.description.as_deref(), Some("A folded description"));

        let plain = skills.iter().find(|skill| skill.id == "plain").unwrap();
        assert_eq!(plain.name, "plain");
        assert_eq!(plain.description, None);
    }

    #[test]
    fn duplicate_ids_resolve_to_the_higher_precedence_source() {
        let cwd = temp_dir("precedence-cwd");
        let home = temp_dir("precedence-home");
        write(
            &home.join(".agents/skills/shared/SKILL.md"),
            "---\nname: Global\n---\n",
        );
        write(
            &cwd.join("skills/shared/SKILL.md"),
            "---\nname: Bundled\n---\n",
        );
        write(
            &cwd.join(".opencode/skills/shared/SKILL.md"),
            "---\nname: OpenCode\n---\n",
        );

        let (skills, _) = discover_skills(&cwd, Some(&home));
        let shared = skills.iter().find(|skill| skill.id == "shared").unwrap();
        assert_eq!(shared.name, "OpenCode");
        assert_eq!(shared.scope, "project");
        assert!(shared.source.contains(".opencode"));
    }

    #[test]
    fn file_listing_skips_excluded_directories_and_caps_the_snapshot() {
        let dir = temp_dir("files");
        write(&dir.join("kept.txt"), "kept");
        write(&dir.join("src/lib.rs"), "lib");
        write(&dir.join("target/debug/ignored.txt"), "ignored");
        write(&dir.join("node_modules/pkg/ignored.txt"), "ignored");
        write(&dir.join(".git/config"), "git");

        let (files, truncated) = discover_files(&dir, 1);
        assert!(truncated, "two allowed files exceed the cap of one");
        assert_eq!(files.len(), 1);

        let (all, _) = discover_files(&dir, FILE_LIMIT);
        assert!(all.contains(&"kept.txt".to_string()));
        assert!(all.contains(&"src/lib.rs".to_string()));
        assert!(!all.iter().any(|path| path.starts_with("target/")));
        assert!(!all.iter().any(|path| path.starts_with("node_modules/")));
        assert!(!all.iter().any(|path| path.starts_with(".git/")));
    }

    #[test]
    fn gitignore_is_respected_and_truncation_is_reported() {
        let dir = temp_dir("gitignore");
        let _ = Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["init", "-q"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        fs::write(dir.join(".gitignore"), "ignored.txt\ntarget/\n").unwrap();
        write(&dir.join("kept.txt"), "kept");
        write(&dir.join("ignored.txt"), "ignored");
        write(&dir.join("target/build.txt"), "ignored");

        let (files, _) = discover_files(&dir, FILE_LIMIT);
        assert!(files.contains(&"kept.txt".to_string()));
        assert!(!files.contains(&"ignored.txt".to_string()));
        assert!(!files.contains(&"target/build.txt".to_string()));

        let (capped, truncated) = discover_files(&dir, 1);
        assert_eq!(capped.len(), 1);
        assert!(truncated, "more than one allowed path must report the cap");
    }

    #[test]
    fn context_lookup_is_rejected_above_the_checkout_root() {
        assert!(!file_allowed("../secret"));
        assert!(!file_allowed("/etc/passwd"));
        assert!(!file_allowed("src/../../secret"));
        assert!(file_allowed("src/lib.rs"));
    }

    #[test]
    fn the_cache_returns_the_snapshot_for_the_requested_session() {
        let cache = ContextCache::default();
        let snapshot = Arc::new(ContextSnapshot {
            files: vec!["a".to_string()],
            ..Default::default()
        });
        cache.insert("ses_a".to_string(), snapshot.clone());
        assert!(Arc::ptr_eq(&cache.get("ses_a").unwrap(), &snapshot));
        assert!(cache.get("ses_b").is_none());
        cache.invalidate("ses_a");
        assert!(cache.get("ses_a").is_none());
    }
}
