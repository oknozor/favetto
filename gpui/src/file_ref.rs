//! Repo-qualified file references and the open/reveal request vocabulary.
//!
//! Files, Changes and (later) terminal hyperlinks all name a file the same way:
//! a repository name plus a `/`-separated path relative to that checkout. The
//! repo name is mandatory, so a reference can never silently apply to whichever
//! checkout happens to be active.
//!
//! This module is deliberately free of GPUI types: the references are plain
//! values that views can construct, serialize and route without a window. The
//! actions themselves live in [`crate::actions`].
#![allow(dead_code)] // The full vocabulary is consumed by the Files/Changes slices.

use serde::{Deserialize, Serialize};

/// A repository and one path relative to its checkout root.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoPath {
    /// The registered repository name.
    pub repo: String,
    /// A repo-relative, `/`-separated path. Never an absolute path.
    pub path: String,
}

impl RepoPath {
    /// Build a repo-qualified path.
    pub fn new(repo: impl Into<String>, path: impl Into<String>) -> Self {
        Self {
            repo: repo.into(),
            path: path.into(),
        }
    }
}

/// A repo-qualified file reference, optionally pointing at a line and column.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRef {
    /// The registered repository name.
    pub repo: String,
    /// A repo-relative, `/`-separated path. Never an absolute path.
    pub path: String,
    /// One-based line number, when the reference points inside a file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    /// One-based column, when the source location includes one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<u32>,
}

impl FileRef {
    /// The bare repo path, dropping the optional line and column.
    pub fn repo_path(&self) -> RepoPath {
        RepoPath {
            repo: self.repo.clone(),
            path: self.path.clone(),
        }
    }
}

/// "Activate this file in the default surface."
///
/// Until a document viewer exists the default handler copies the repo-relative
/// path and shows the standard copy toast; once a viewer lands the same request
/// opens it. The action vocabulary does not change.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OpenFileRequest {
    /// A file without a source position.
    RepoPath(RepoPath),
    /// A file with an optional source position.
    FileRef(FileRef),
}

impl OpenFileRequest {
    /// The repository name this request belongs to.
    pub fn repo(&self) -> &str {
        match self {
            Self::RepoPath(path) => &path.repo,
            Self::FileRef(file) => &file.repo,
        }
    }

    /// The repo-relative path this request targets.
    pub fn path(&self) -> &str {
        match self {
            Self::RepoPath(path) => &path.path,
            Self::FileRef(file) => &file.path,
        }
    }

    /// Normalize both variants to a bare repo path.
    pub fn repo_path(&self) -> RepoPath {
        match self {
            Self::RepoPath(path) => path.clone(),
            Self::FileRef(file) => file.repo_path(),
        }
    }
}

/// "Show this file in the Files panel."
///
/// Reveal never opens a viewer: the Files panel selects the path (and the
/// fallback copies it) so a request cannot change the user's reading surface.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RevealFileRequest {
    /// A file without a source position.
    RepoPath(RepoPath),
    /// A file with an optional source position.
    FileRef(FileRef),
}

impl RevealFileRequest {
    /// The repository name this request belongs to.
    pub fn repo(&self) -> &str {
        match self {
            Self::RepoPath(path) => &path.repo,
            Self::FileRef(file) => &file.repo,
        }
    }

    /// The repo-relative path this request targets.
    pub fn path(&self) -> &str {
        match self {
            Self::RepoPath(path) => &path.path,
            Self::FileRef(file) => &file.path,
        }
    }

    /// Normalize both variants to a bare repo path.
    pub fn repo_path(&self) -> RepoPath {
        match self {
            Self::RepoPath(path) => path.clone(),
            Self::FileRef(file) => file.repo_path(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn file_ref() -> FileRef {
        FileRef {
            repo: "favetto".to_string(),
            path: "gpui/src/state.rs".to_string(),
            line: Some(42),
            column: Some(7),
        }
    }

    #[test]
    fn a_file_ref_keeps_its_repo_path_and_position() {
        let file = file_ref();
        assert_eq!(
            file.repo_path(),
            RepoPath::new("favetto", "gpui/src/state.rs")
        );
        assert_eq!(file.line, Some(42));
        assert_eq!(file.column, Some(7));

        let open = OpenFileRequest::FileRef(file.clone());
        assert_eq!(open.repo(), "favetto");
        assert_eq!(open.path(), "gpui/src/state.rs");
        assert_eq!(
            open.repo_path(),
            RepoPath::new("favetto", "gpui/src/state.rs")
        );
    }

    #[test]
    fn open_and_reveal_route_the_same_repo_qualified_path() {
        let path = RepoPath::new("web", "src/main.rs");
        let open = OpenFileRequest::RepoPath(path.clone());
        let reveal = RevealFileRequest::RepoPath(path.clone());
        assert_eq!(open.repo(), "web");
        assert_eq!(reveal.repo(), "web");
        assert_eq!(open.path(), "src/main.rs");
        assert_eq!(reveal.path(), "src/main.rs");
        assert_eq!(open.repo_path(), reveal.repo_path());

        let file = file_ref();
        let open = OpenFileRequest::FileRef(file.clone());
        let reveal = RevealFileRequest::FileRef(file);
        assert_eq!(open.repo_path(), reveal.repo_path());
        assert_eq!(open.repo_path().repo, "favetto");
    }

    #[test]
    fn the_requests_serialize_with_their_kind_and_repo_name() {
        let open = OpenFileRequest::FileRef(file_ref());
        let reveal = RevealFileRequest::RepoPath(RepoPath::new("web", "README.md"));

        assert_eq!(
            serde_json::to_value(&open).unwrap(),
            json!({
                "FileRef": {
                    "repo": "favetto",
                    "path": "gpui/src/state.rs",
                    "line": 42,
                    "column": 7
                }
            })
        );
        assert_eq!(
            serde_json::to_value(&reveal).unwrap(),
            json!({
                "RepoPath": {
                    "repo": "web",
                    "path": "README.md"
                }
            })
        );
        assert!(
            serde_json::to_string(&open).unwrap().contains("favetto"),
            "the repo name is never dropped during serialization"
        );

        let open: OpenFileRequest = serde_json::from_value(json!({
            "FileRef": {
                "repo": "favetto",
                "path": "gpui/src/state.rs",
                "line": 42,
                "column": 7
            }
        }))
        .unwrap();
        assert_eq!(open, OpenFileRequest::FileRef(file_ref()));

        let reveal: RevealFileRequest = serde_json::from_value(json!({
            "RepoPath": {
                "repo": "web",
                "path": "README.md"
            }
        }))
        .unwrap();
        assert_eq!(
            reveal,
            RevealFileRequest::RepoPath(RepoPath::new("web", "README.md"))
        );
    }

    #[test]
    fn an_absent_position_serializes_without_optional_keys() {
        let file = FileRef {
            repo: "favetto".to_string(),
            path: "Cargo.toml".to_string(),
            line: None,
            column: None,
        };
        let value = serde_json::to_value(&file).unwrap();
        assert_eq!(
            value,
            json!({ "repo": "favetto", "path": "Cargo.toml" }),
            "missing line/column must not become ambiguous nulls"
        );

        let round_trip: FileRef = serde_json::from_value(value).unwrap();
        assert_eq!(round_trip, file);
    }
}
