//! The pure model behind the read-only file viewer opened from Files.
//!
//! Everything here is GPUI-free: language detection delegation, request
//! identity/stale-reply rejection, explicit content states, the syntax-span
//! cache and the document built for the shared [`crate::views::document`]
//! surface. Tree-sitter parsing itself lives in [`crate::syntax`] and runs off
//! the UI thread; this model only schedules a highlight job once per new
//! repo/path/content-hash key and accepts the result if the file is still
//! current.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use favetto_wire::rpc::{RepoFileStatus, ReposReadFileResult};

use crate::document::Document;
#[cfg(test)]
use crate::syntax;
use crate::syntax::{FileLanguage, SyntaxSpan};

/// How many parsed syntax maps stay cached in one session.
pub const SYNTAX_CACHE_CAPACITY: usize = 16;

/// A repo-qualified file target (no client filesystem path).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FileTarget {
    pub repo: String,
    pub path: String,
}

impl FileTarget {
    pub fn new(repo: impl Into<String>, path: impl Into<String>) -> Self {
        Self {
            repo: repo.into(),
            path: path.into(),
        }
    }
}

/// One in-flight `repos.read_file` request. The id, repo and path all scope
/// the reply so a slow response can never paint another repo or file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileRequest {
    pub request_id: u64,
    pub repo: String,
    pub path: String,
}

impl FileRequest {
    pub fn target(&self) -> FileTarget {
        FileTarget::new(self.repo.clone(), self.path.clone())
    }
}

/// Cache key for a highlighted document. The content hash invalidates a stale
/// parse when Reload returns new bytes for the same path.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SyntaxKey {
    pub repo: String,
    pub path: String,
    pub content_hash: u64,
}

/// Work handed to a background Tree-sitter parse.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HighlightJob {
    pub key: SyntaxKey,
    pub language: FileLanguage,
    pub content: String,
    pub request_id: u64,
}

/// A loaded, displayable file. Syntax may still be pending
/// (`highlighted == false`) while the background parse runs.
#[derive(Clone, Debug)]
pub struct LoadedFile {
    pub target: FileTarget,
    pub language: FileLanguage,
    pub content: String,
    pub document: Document,
    pub truncated: bool,
    #[allow(dead_code)] // Retained for display/tests; content is bounded.
    pub bytes: u64,
    pub content_hash: u64,
    pub highlighted: bool,
}

impl LoadedFile {
    pub fn syntax_key(&self) -> SyntaxKey {
        SyntaxKey {
            repo: self.target.repo.clone(),
            path: self.target.path.clone(),
            content_hash: self.content_hash,
        }
    }
}

/// The explicit state of the file viewer surface.
#[derive(Clone, Debug)]
pub enum FileView {
    Closed,
    Loading { target: FileTarget },
    Highlighting { file: LoadedFile },
    Ready { file: LoadedFile },
    Empty { target: FileTarget },
    Binary { target: FileTarget, reason: String },
    InvalidUtf8 { target: FileTarget, reason: String },
    Unavailable { target: FileTarget, reason: String },
    Missing { target: FileTarget, reason: String },
    NotAFile { target: FileTarget, reason: String },
    InvalidPath { target: FileTarget, reason: String },
    Symlink { target: FileTarget, reason: String },
    PermissionDenied { target: FileTarget, reason: String },
    Stale { target: FileTarget, reason: String },
    Error { target: FileTarget, message: String },
}

impl FileView {
    pub fn target(&self) -> Option<&FileTarget> {
        match self {
            Self::Closed => None,
            Self::Loading { target }
            | Self::Empty { target }
            | Self::Binary { target, .. }
            | Self::InvalidUtf8 { target, .. }
            | Self::Unavailable { target, .. }
            | Self::Missing { target, .. }
            | Self::NotAFile { target, .. }
            | Self::InvalidPath { target, .. }
            | Self::Symlink { target, .. }
            | Self::PermissionDenied { target, .. }
            | Self::Stale { target, .. }
            | Self::Error { target, .. } => Some(target),
            Self::Highlighting { file } | Self::Ready { file } => Some(&file.target),
        }
    }

    pub fn is_closed(&self) -> bool {
        matches!(self, Self::Closed)
    }

    pub fn loaded(&self) -> Option<&LoadedFile> {
        match self {
            Self::Ready { file } => Some(file),
            _ => None,
        }
    }
}

/// Result of feeding one daemon reply into the model.
#[derive(Debug)]
pub enum AcceptOutcome {
    /// Stale repo/path/request id: the reply was dropped.
    Rejected,
    /// Applied; `Some(job)` means a background highlight should be scheduled.
    Applied(Option<HighlightJob>),
}

#[derive(Default)]
struct SyntaxCache {
    entries: Vec<(SyntaxKey, Vec<Vec<SyntaxSpan>>)>,
}

impl SyntaxCache {
    fn get(&self, key: &SyntaxKey) -> Option<Vec<Vec<SyntaxSpan>>> {
        self.entries
            .iter()
            .find(|(cached, _)| cached == key)
            .map(|(_, spans)| spans.clone())
    }

    fn insert(&mut self, key: SyntaxKey, spans: Vec<Vec<SyntaxSpan>>) {
        if let Some((_, existing)) = self.entries.iter_mut().find(|(cached, _)| cached == &key) {
            *existing = spans;
            return;
        }
        if self.entries.len() >= SYNTAX_CACHE_CAPACITY {
            self.entries.remove(0);
        }
        self.entries.push((key, spans));
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }
}

/// Session-scoped file viewer state (one file open at a time).
pub struct FileViewState {
    view: FileView,
    request: Option<FileRequest>,
    next_request_id: u64,
    cache: SyntaxCache,
    last_loaded: Option<FileTarget>,
    generation: u64,
}

impl Default for FileViewState {
    fn default() -> Self {
        Self {
            view: FileView::Closed,
            request: None,
            next_request_id: 0,
            cache: SyntaxCache::default(),
            last_loaded: None,
            generation: 0,
        }
    }
}

impl FileViewState {
    pub fn view(&self) -> &FileView {
        &self.view
    }

    pub fn is_open(&self) -> bool {
        !self.view.is_closed()
    }

    #[allow(dead_code)] // Asserted by callers/tests; request identity stays private otherwise.
    pub fn request(&self) -> Option<&FileRequest> {
        self.request.as_ref()
    }

    /// Bumped whenever the painted viewer surface should be replaced (new
    /// target, accepted reply, highlight completion, closed).
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn loaded(&self) -> Option<&LoadedFile> {
        self.view.loaded()
    }

    pub fn document(&self) -> Option<&Document> {
        self.loaded().map(|file| &file.document)
    }

    pub fn content(&self) -> Option<&str> {
        self.loaded().map(|file| file.content.as_str())
    }

    pub fn target(&self) -> Option<&FileTarget> {
        self.view.target()
    }

    #[allow(dead_code)]
    pub fn is_highlighting(&self) -> bool {
        matches!(self.view, FileView::Highlighting { .. })
    }

    /// Start opening/replacing the current file. Any older in-flight request
    /// is invalidated by the new request id, and a different target clears the
    /// stale-detection record.
    pub fn begin_open(&mut self, repo: impl Into<String>, path: impl Into<String>) -> FileRequest {
        self.next_request_id = self.next_request_id.wrapping_add(1);
        let request = FileRequest {
            request_id: self.next_request_id,
            repo: repo.into(),
            path: path.into(),
        };
        let target = request.target();
        if self.last_loaded.as_ref() != Some(&target) {
            self.last_loaded = None;
        }
        self.request = Some(request.clone());
        self.view = FileView::Loading { target };
        self.generation = self.generation.wrapping_add(1);
        request
    }

    /// Reload the currently open file, invalidating its previous request id.
    pub fn begin_reload(&mut self) -> Option<FileRequest> {
        let target = self.target()?.clone();
        Some(self.begin_open(target.repo, target.path))
    }

    /// Start a background refresh for the currently open file without replacing
    /// the visible content with a loading state. A newer request id invalidates
    /// any older in-flight read; the accepted reply still updates in place and
    /// a previously loaded file that vanished becomes stale.
    pub fn begin_refresh(&mut self) -> Option<FileRequest> {
        let target = self.target()?.clone();
        self.next_request_id = self.next_request_id.wrapping_add(1);
        let request = FileRequest {
            request_id: self.next_request_id,
            repo: target.repo,
            path: target.path,
        };
        self.request = Some(request.clone());
        Some(request)
    }

    /// Close the viewer and drop any in-flight request. The syntax cache is
    /// content-addressed and stays bounded, so reopening unchanged content can
    /// reuse it.
    pub fn close(&mut self) {
        self.request = None;
        self.last_loaded = None;
        if !self.view.is_closed() {
            self.view = FileView::Closed;
            self.generation = self.generation.wrapping_add(1);
        }
    }

    /// Invalidate the viewer when the active repository changes. Opening the
    /// same repo again leaves the file alone.
    pub fn invalidate_repo(&mut self, active_repo: Option<&str>) {
        let Some(target) = self.view.target() else {
            self.request = None;
            return;
        };
        if active_repo != Some(target.repo.as_str()) {
            self.close();
        }
    }

    /// A Files-panel refresh invalidates an in-flight read so a late reply can
    /// never replace the refreshed tree's state.
    pub fn invalidate_pending_on_refresh(&mut self) {
        if self.request.take().is_none() {
            return;
        }
        if let Some(target) = self.view.target().cloned() {
            match self.view {
                FileView::Loading { .. } | FileView::Highlighting { .. } => {
                    self.view = FileView::Stale {
                        target,
                        reason: "The repository files were refreshed before the read completed. Reload to try again.".to_string(),
                    };
                    self.generation = self.generation.wrapping_add(1);
                }
                _ => {}
            }
        }
    }

    /// After a fresh `repos.files` snapshot, a currently displayed file that
    /// disappeared from the snapshot becomes an explicit stale state instead
    /// of keeping stale content under the old path.
    pub fn reconcile_files_snapshot(&mut self, repo: &str, files: &[String]) -> bool {
        let Some(target) = self.view.target().cloned() else {
            return false;
        };
        if target.repo != repo {
            return false;
        }
        let present = files.iter().any(|candidate| candidate == &target.path);
        if present {
            return false;
        }
        let had_content = matches!(self.view, FileView::Ready { .. } | FileView::Empty { .. });
        if !had_content {
            return false;
        }
        self.request = None;
        self.last_loaded = None;
        self.view = FileView::Stale {
            target,
            reason: "The file is no longer present in the refreshed repository snapshot."
                .to_string(),
        };
        self.generation = self.generation.wrapping_add(1);
        true
    }

    /// Accept one `repos.read_file` result if its request is still current.
    pub fn accept(&mut self, request: &FileRequest, result: ReposReadFileResult) -> AcceptOutcome {
        if self.request.as_ref() != Some(request)
            || result.repo != request.repo
            || result.path != request.path
        {
            return AcceptOutcome::Rejected;
        }
        self.request = None;
        let target = request.target();
        self.generation = self.generation.wrapping_add(1);

        let reason = result
            .reason
            .clone()
            .unwrap_or_else(|| "The file could not be read.".to_string());

        match result.status {
            RepoFileStatus::Ok => {
                if result.content.is_empty() {
                    self.last_loaded = Some(target.clone());
                    self.view = FileView::Empty { target };
                    return AcceptOutcome::Applied(None);
                }
                let language = FileLanguage::detect(&request.path);
                let content_hash = hash_content(&result.content);
                let key = SyntaxKey {
                    repo: target.repo.clone(),
                    path: target.path.clone(),
                    content_hash,
                };
                let mut document =
                    Document::from_text(&result.content).with_truncated(result.truncated);
                if let Some(spans) = self.cache.get(&key) {
                    document = Document::from_text_with_spans(&result.content, spans)
                        .with_truncated(result.truncated);
                    let file = LoadedFile {
                        target: target.clone(),
                        language,
                        content: result.content,
                        document,
                        truncated: result.truncated,
                        bytes: result.bytes,
                        content_hash,
                        highlighted: language != FileLanguage::Plain,
                    };
                    self.last_loaded = Some(target);
                    self.view = FileView::Ready { file };
                    return AcceptOutcome::Applied(None);
                }
                if language == FileLanguage::Plain {
                    let file = LoadedFile {
                        target: target.clone(),
                        language,
                        content: result.content,
                        document,
                        truncated: result.truncated,
                        bytes: result.bytes,
                        content_hash,
                        highlighted: false,
                    };
                    self.last_loaded = Some(target);
                    self.view = FileView::Ready { file };
                    return AcceptOutcome::Applied(None);
                }
                let file = LoadedFile {
                    target,
                    language,
                    content: result.content.clone(),
                    document,
                    truncated: result.truncated,
                    bytes: result.bytes,
                    content_hash,
                    highlighted: false,
                };
                self.view = FileView::Highlighting { file };
                AcceptOutcome::Applied(Some(HighlightJob {
                    key,
                    language,
                    content: result.content,
                    request_id: request.request_id,
                }))
            }
            RepoFileStatus::Binary => {
                self.last_loaded = None;
                self.view = FileView::Binary { target, reason };
                AcceptOutcome::Applied(None)
            }
            RepoFileStatus::InvalidUtf8 => {
                self.last_loaded = None;
                self.view = FileView::InvalidUtf8 { target, reason };
                AcceptOutcome::Applied(None)
            }
            status => {
                let previously_loaded = self.last_loaded.as_ref() == Some(&target);
                if previously_loaded
                    && matches!(
                        status,
                        RepoFileStatus::Unavailable
                            | RepoFileStatus::Missing
                            | RepoFileStatus::NotAFile
                            | RepoFileStatus::Symlink
                            | RepoFileStatus::PermissionDenied
                    )
                {
                    self.last_loaded = None;
                    self.view = FileView::Stale { target, reason };
                    return AcceptOutcome::Applied(None);
                }
                self.last_loaded = None;
                self.view = match status {
                    RepoFileStatus::Unavailable => FileView::Unavailable { target, reason },
                    RepoFileStatus::Missing => FileView::Missing { target, reason },
                    RepoFileStatus::NotAFile => FileView::NotAFile { target, reason },
                    RepoFileStatus::InvalidPath => FileView::InvalidPath { target, reason },
                    RepoFileStatus::Symlink => FileView::Symlink { target, reason },
                    RepoFileStatus::PermissionDenied => {
                        FileView::PermissionDenied { target, reason }
                    }
                    RepoFileStatus::Ok | RepoFileStatus::Binary | RepoFileStatus::InvalidUtf8 => {
                        unreachable!("handled above")
                    }
                };
                AcceptOutcome::Applied(None)
            }
        }
    }

    /// Feed the completed background highlight for `job`'s key. Returns false
    /// when the file was closed/replaced in the meantime.
    pub fn complete_highlight(&mut self, key: &SyntaxKey, spans: Vec<Vec<SyntaxSpan>>) -> bool {
        let FileView::Highlighting { file } = &mut self.view else {
            return false;
        };
        if &file.syntax_key() != key {
            return false;
        }
        file.document = Document::from_text_with_spans(&file.content, spans.clone())
            .with_truncated(file.truncated);
        file.highlighted = true;
        self.cache.insert(key.clone(), spans);
        let file = file.clone();
        self.last_loaded = Some(file.target.clone());
        self.view = FileView::Ready { file };
        self.generation = self.generation.wrapping_add(1);
        true
    }

    /// Resolve a transport/RPC read failure for the current request.
    pub fn fail(&mut self, request: &FileRequest, message: impl Into<String>) -> bool {
        if self.request.as_ref() != Some(request) {
            return false;
        }
        self.request = None;
        self.generation = self.generation.wrapping_add(1);
        self.view = FileView::Error {
            target: request.target(),
            message: message.into(),
        };
        true
    }

    #[cfg(test)]
    pub(crate) fn cache_len(&self) -> usize {
        self.cache.len()
    }
}

fn hash_content(content: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    content.hash(&mut hasher);
    hasher.finish()
}

/// Convenience used by the headless/model tests.
#[cfg(test)]
pub fn highlight_job_lines(job: &HighlightJob) -> Vec<Vec<SyntaxSpan>> {
    syntax::highlight_lines(job.language, &job.content)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(
        repo: &str,
        path: &str,
        status: RepoFileStatus,
        content: &str,
    ) -> ReposReadFileResult {
        ReposReadFileResult {
            repo: repo.to_string(),
            path: path.to_string(),
            available: !matches!(
                status,
                RepoFileStatus::Unavailable
                    | RepoFileStatus::Missing
                    | RepoFileStatus::NotAFile
                    | RepoFileStatus::InvalidPath
                    | RepoFileStatus::Symlink
                    | RepoFileStatus::PermissionDenied
            ),
            status,
            reason: (!matches!(status, RepoFileStatus::Ok)).then(|| "test reason".to_string()),
            content: content.to_string(),
            truncated: false,
            bytes: content.len() as u64,
        }
    }

    fn open_and_accept(
        state: &mut FileViewState,
        repo: &str,
        path: &str,
        content: &str,
    ) -> AcceptOutcome {
        let request = state.begin_open(repo, path);
        let outcome = state.accept(&request, result(repo, path, RepoFileStatus::Ok, content));
        if let AcceptOutcome::Applied(Some(job)) = &outcome {
            let spans = highlight_job_lines(job);
            state.complete_highlight(&job.key, spans);
        }
        outcome
    }

    #[test]
    fn opening_loads_once_highlights_in_background_and_caches_by_content_hash() {
        let mut state = FileViewState::default();
        let request = state.begin_open("favetto", "src/lib.rs");
        assert!(matches!(state.view(), FileView::Loading { .. }));

        let outcome = state.accept(
            &request,
            result(
                "favetto",
                "src/lib.rs",
                RepoFileStatus::Ok,
                "fn main() {}\n",
            ),
        );
        let AcceptOutcome::Applied(Some(job)) = outcome else {
            panic!("first load must schedule a highlight job");
        };
        assert!(matches!(state.view(), FileView::Highlighting { .. }));
        assert_eq!(job.language, FileLanguage::Rust);

        let spans = highlight_job_lines(&job);
        assert!(state.complete_highlight(&job.key, spans));
        assert!(matches!(state.view(), FileView::Ready { .. }));
        assert!(state.loaded().is_some_and(|file| file.highlighted));
        assert_eq!(state.cache_len(), 1);

        // Closing and reopening the unchanged content hits the cache: no
        // second parse is scheduled.
        state.close();
        assert!(!state.is_open());
        let outcome = open_and_accept(&mut state, "favetto", "src/lib.rs", "fn main() {}\n");
        assert!(
            matches!(outcome, AcceptOutcome::Applied(None)),
            "cache hit must not re-parse"
        );
        assert!(matches!(state.view(), FileView::Ready { .. }));
        assert_eq!(state.cache_len(), 1);

        // New content at the same path misses the cache and schedules a parse.
        let outcome = open_and_accept(&mut state, "favetto", "src/lib.rs", "fn main() { 1; }\n");
        assert!(matches!(outcome, AcceptOutcome::Applied(Some(_))));
    }

    #[test]
    fn stale_replies_for_old_requests_or_other_repos_and_paths_are_dropped() {
        let mut state = FileViewState::default();
        let first = state.begin_open("alpha", "src/lib.rs");
        let second = state.begin_open("alpha", "README.md");
        assert!(matches!(
            state.accept(
                &first,
                result("alpha", "src/lib.rs", RepoFileStatus::Ok, "old")
            ),
            AcceptOutcome::Rejected
        ));
        assert!(matches!(state.view(), FileView::Loading { .. }));
        assert!(matches!(
            state.accept(
                &second,
                result("beta", "README.md", RepoFileStatus::Ok, "wrong repo")
            ),
            AcceptOutcome::Rejected
        ));
        assert!(matches!(
            state.accept(
                &second,
                result("alpha", "other.md", RepoFileStatus::Ok, "wrong path")
            ),
            AcceptOutcome::Rejected
        ));

        let mut state = FileViewState::default();
        let request = state.begin_open("alpha", "a.txt");
        state.invalidate_repo(Some("beta"));
        assert!(!state.is_open());
        assert!(matches!(
            state.accept(&request, result("alpha", "a.txt", RepoFileStatus::Ok, "x")),
            AcceptOutcome::Rejected
        ));
    }

    #[test]
    fn binary_invalid_utf8_empty_truncated_missing_and_stale_states_are_explicit() {
        let mut state = FileViewState::default();

        let request = state.begin_open("favetto", "image.bin");
        state.accept(
            &request,
            result("favetto", "image.bin", RepoFileStatus::Binary, ""),
        );
        assert!(matches!(state.view(), FileView::Binary { .. }));

        let request = state.begin_open("favetto", "bad.txt");
        state.accept(
            &request,
            result("favetto", "bad.txt", RepoFileStatus::InvalidUtf8, ""),
        );
        assert!(matches!(state.view(), FileView::InvalidUtf8 { .. }));

        let request = state.begin_open("favetto", "empty.txt");
        state.accept(
            &request,
            result("favetto", "empty.txt", RepoFileStatus::Ok, ""),
        );
        assert!(matches!(state.view(), FileView::Empty { .. }));

        let request = state.begin_open("favetto", "notes.txt");
        state.accept(
            &request,
            result("favetto", "notes.txt", RepoFileStatus::Ok, "plain text\n"),
        );
        assert!(matches!(state.view(), FileView::Ready { .. }));
        assert_eq!(state.document().unwrap().text(), "plain text\n");

        let mut truncated = result("favetto", "trunc.txt", RepoFileStatus::Ok, "one\ntwo\n");
        truncated.truncated = true;
        let request = state.begin_open("favetto", "trunc.txt");
        state.accept(&request, truncated);
        assert!(state.document().is_some_and(|document| document.truncated));

        // Reload of a previously loaded file that disappeared becomes stale,
        // not another path's content.
        let request = state.begin_open("favetto", "gone.txt");
        state.accept(
            &request,
            result("favetto", "gone.txt", RepoFileStatus::Ok, "still here\n"),
        );
        assert!(matches!(state.view(), FileView::Ready { .. }));
        let request = state.begin_reload().expect("reload request");
        state.accept(
            &request,
            result("favetto", "gone.txt", RepoFileStatus::Missing, ""),
        );
        assert!(matches!(state.view(), FileView::Stale { .. }));
        assert!(state.document().is_none());

        let request = state.begin_open("favetto", "missing.txt");
        state.accept(
            &request,
            result("favetto", "missing.txt", RepoFileStatus::Missing, ""),
        );
        assert!(matches!(state.view(), FileView::Missing { .. }));
    }

    #[test]
    fn files_refresh_invalidates_pending_reads_and_marks_missing_open_files_stale() {
        let mut state = FileViewState::default();
        let request = state.begin_open("favetto", "src/lib.rs");
        state.invalidate_pending_on_refresh();
        assert!(matches!(state.view(), FileView::Stale { .. }));
        assert!(matches!(
            state.accept(
                &request,
                result("favetto", "src/lib.rs", RepoFileStatus::Ok, "late")
            ),
            AcceptOutcome::Rejected
        ));

        let mut state = FileViewState::default();
        open_and_accept(&mut state, "favetto", "src/lib.rs", "fn main() {}\n");
        assert!(matches!(state.view(), FileView::Ready { .. }));
        assert!(state.reconcile_files_snapshot("favetto", &["README.md".to_string()]));
        assert!(matches!(state.view(), FileView::Stale { .. }));
        assert!(state.document().is_none());
    }

    #[test]
    fn live_refresh_keeps_the_current_content_visible_and_updates_in_place() {
        let mut state = FileViewState::default();
        open_and_accept(&mut state, "favetto", "notes.txt", "old\n");
        assert!(matches!(state.view(), FileView::Ready { .. }));
        let generation = state.generation();

        let request = state.begin_refresh().expect("refresh request");
        assert!(matches!(state.view(), FileView::Ready { .. }));
        assert_eq!(state.content(), Some("old\n"));
        assert_eq!(state.generation(), generation);

        // The old in-flight request (if any) is superseded by the refresh id.
        assert!(state.begin_refresh().expect("second refresh").request_id > request.request_id);
        assert!(matches!(
            state.accept(
                &request,
                result("favetto", "notes.txt", RepoFileStatus::Ok, "stale\n")
            ),
            AcceptOutcome::Rejected
        ));

        let latest = state.request().cloned().expect("latest request");
        state.accept(
            &latest,
            result("favetto", "notes.txt", RepoFileStatus::Ok, "new\n"),
        );
        assert_eq!(state.content(), Some("new\n"));
        assert!(state.generation() > generation);
    }

    #[test]
    fn a_failed_transport_reply_exposes_error_and_accepts_retry() {
        let mut state = FileViewState::default();
        let request = state.begin_open("favetto", "README.md");
        assert!(state.fail(&request, "Could not read README.md: offline."));
        assert!(matches!(state.view(), FileView::Error { .. }));
        assert!(!state.fail(&request, "duplicate"));
        let retry = state.begin_reload().expect("retry request");
        assert!(retry.request_id > request.request_id);
    }
}
