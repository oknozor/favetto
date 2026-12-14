//! Pure file-type icon and MIME resolver for repository paths.
//!
//! The Files panel only receives repo-relative path strings from `repos.files`.
//! It never reads file bytes or the client filesystem, so icon selection and
//! MIME inference are deterministic functions of the path list alone.
//!
//! Resolution precedence follows Zed's icon-theme model:
//!
//! 1. exact well-known filename/stem matches (`Dockerfile`, `Cargo.toml`,
//!    `.gitignore`, `LICENSE`, `README`, ...), including common compound names
//!    such as `docker-compose.yml` and `*.d.ts`;
//! 2. extension/suffix lookup, case-insensitively, including compound suffixes
//!    such as `.rs.in` and `.tar.gz`;
//! 3. MIME/type-category fallback for extensions that resolve to a known family
//!    (for example `image/heic` still gets the image icon);
//! 4. the generic file icon and `application/octet-stream`.
//!
//! Directories are resolved separately: expanded and collapsed folders have
//! distinct icon keys, and a few well-known directory names carry a named
//! directory icon.

use crate::components::{FILE_GLYPH, FOLDER_GLYPH};

/// A stable icon key in the bundled file-icon pack.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileIcon {
    FolderCollapsed,
    FolderExpanded,
    FolderNodeModules,
    FolderGit,
    FolderGithub,
    FolderSource,
    FolderTests,
    GenericFile,
    Rust,
    TypeScript,
    JavaScript,
    Json,
    Toml,
    Yaml,
    Markdown,
    Docker,
    Image,
    Archive,
    Python,
    Go,
    C,
    Cpp,
    Shell,
    Sql,
    Html,
    Css,
    Lock,
    Pdf,
    Audio,
    Video,
    Document,
    Config,
    Git,
    License,
}

impl FileIcon {
    /// Every icon key in the bundled pack. Asset tests iterate this list so a
    /// new variant cannot ship without its SVG.
    pub const ALL: &'static [FileIcon] = &[
        FileIcon::FolderCollapsed,
        FileIcon::FolderExpanded,
        FileIcon::FolderNodeModules,
        FileIcon::FolderGit,
        FileIcon::FolderGithub,
        FileIcon::FolderSource,
        FileIcon::FolderTests,
        FileIcon::GenericFile,
        FileIcon::Rust,
        FileIcon::TypeScript,
        FileIcon::JavaScript,
        FileIcon::Json,
        FileIcon::Toml,
        FileIcon::Yaml,
        FileIcon::Markdown,
        FileIcon::Docker,
        FileIcon::Image,
        FileIcon::Archive,
        FileIcon::Python,
        FileIcon::Go,
        FileIcon::C,
        FileIcon::Cpp,
        FileIcon::Shell,
        FileIcon::Sql,
        FileIcon::Html,
        FileIcon::Css,
        FileIcon::Lock,
        FileIcon::Pdf,
        FileIcon::Audio,
        FileIcon::Video,
        FileIcon::Document,
        FileIcon::Config,
        FileIcon::Git,
        FileIcon::License,
    ];

    /// Stable lowercase key for the icon variant.
    #[allow(dead_code)] // Public lookup key; views currently use `asset_path`.
    pub const fn key(self) -> &'static str {
        match self {
            FileIcon::FolderCollapsed => "folder",
            FileIcon::FolderExpanded => "folder_open",
            FileIcon::FolderNodeModules => "folder_node",
            FileIcon::FolderGit => "folder_git",
            FileIcon::FolderGithub => "folder_github",
            FileIcon::FolderSource => "folder_src",
            FileIcon::FolderTests => "folder_test",
            FileIcon::GenericFile => "file",
            FileIcon::Rust => "rust",
            FileIcon::TypeScript => "typescript",
            FileIcon::JavaScript => "javascript",
            FileIcon::Json => "json",
            FileIcon::Toml => "toml",
            FileIcon::Yaml => "yaml",
            FileIcon::Markdown => "markdown",
            FileIcon::Docker => "docker",
            FileIcon::Image => "image",
            FileIcon::Archive => "archive",
            FileIcon::Python => "python",
            FileIcon::Go => "go",
            FileIcon::C => "c",
            FileIcon::Cpp => "cpp",
            FileIcon::Shell => "shell",
            FileIcon::Sql => "sql",
            FileIcon::Html => "html",
            FileIcon::Css => "css",
            FileIcon::Lock => "lock",
            FileIcon::Pdf => "pdf",
            FileIcon::Audio => "audio",
            FileIcon::Video => "video",
            FileIcon::Document => "document",
            FileIcon::Config => "config",
            FileIcon::Git => "git",
            FileIcon::License => "license",
        }
    }

    /// Asset path served by [`crate::assets::Assets`].
    pub const fn asset_path(self) -> &'static str {
        match self {
            FileIcon::FolderCollapsed => "icons/file_icons/folder.svg",
            FileIcon::FolderExpanded => "icons/file_icons/folder_open.svg",
            FileIcon::FolderNodeModules => "icons/file_icons/folder_node.svg",
            FileIcon::FolderGit => "icons/file_icons/folder_git.svg",
            FileIcon::FolderGithub => "icons/file_icons/folder_github.svg",
            FileIcon::FolderSource => "icons/file_icons/folder_src.svg",
            FileIcon::FolderTests => "icons/file_icons/folder_test.svg",
            FileIcon::GenericFile => "icons/file_icons/file.svg",
            FileIcon::Rust => "icons/file_icons/rust.svg",
            FileIcon::TypeScript => "icons/file_icons/typescript.svg",
            FileIcon::JavaScript => "icons/file_icons/javascript.svg",
            FileIcon::Json => "icons/file_icons/json.svg",
            FileIcon::Toml => "icons/file_icons/toml.svg",
            FileIcon::Yaml => "icons/file_icons/yaml.svg",
            FileIcon::Markdown => "icons/file_icons/markdown.svg",
            FileIcon::Docker => "icons/file_icons/docker.svg",
            FileIcon::Image => "icons/file_icons/image.svg",
            FileIcon::Archive => "icons/file_icons/archive.svg",
            FileIcon::Python => "icons/file_icons/python.svg",
            FileIcon::Go => "icons/file_icons/go.svg",
            FileIcon::C => "icons/file_icons/c.svg",
            FileIcon::Cpp => "icons/file_icons/cpp.svg",
            FileIcon::Shell => "icons/file_icons/shell.svg",
            FileIcon::Sql => "icons/file_icons/sql.svg",
            FileIcon::Html => "icons/file_icons/html.svg",
            FileIcon::Css => "icons/file_icons/css.svg",
            FileIcon::Lock => "icons/file_icons/lock.svg",
            FileIcon::Pdf => "icons/file_icons/pdf.svg",
            FileIcon::Audio => "icons/file_icons/audio.svg",
            FileIcon::Video => "icons/file_icons/video.svg",
            FileIcon::Document => "icons/file_icons/document.svg",
            FileIcon::Config => "icons/file_icons/config.svg",
            FileIcon::Git => "icons/file_icons/git.svg",
            FileIcon::License => "icons/file_icons/license.svg",
        }
    }

    /// The fallback text glyph used by places that do not render SVGs yet.
    #[allow(dead_code)] // Shared fallback contract; retained for non-SVG surfaces.
    pub const fn fallback_glyph(self) -> &'static str {
        match self {
            FileIcon::FolderCollapsed
            | FileIcon::FolderExpanded
            | FileIcon::FolderNodeModules
            | FileIcon::FolderGit
            | FileIcon::FolderGithub
            | FileIcon::FolderSource
            | FileIcon::FolderTests => FOLDER_GLYPH,
            _ => FILE_GLYPH,
        }
    }

    /// Whether this key is a directory icon.
    #[allow(dead_code)] // Public key classification for callers and tests.
    pub const fn is_directory(self) -> bool {
        matches!(
            self,
            FileIcon::FolderCollapsed
                | FileIcon::FolderExpanded
                | FileIcon::FolderNodeModules
                | FileIcon::FolderGit
                | FileIcon::FolderGithub
                | FileIcon::FolderSource
                | FileIcon::FolderTests
        )
    }
}

/// The resolved icon key and inferred MIME type for a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileTypeInfo {
    /// The icon key to render.
    pub icon: FileIcon,
    /// The inferred MIME type (`application/octet-stream` when unknown).
    pub mime: &'static str,
}

/// Resolve a repo-relative path (or basename) to its icon key and MIME type.
///
/// `expanded` only affects directory rows.
pub fn resolve_path(path: &str, is_dir: bool, expanded: bool) -> FileTypeInfo {
    let name = path.rsplit('/').next().unwrap_or(path);

    if is_dir {
        return FileTypeInfo {
            icon: directory_icon(name, expanded),
            mime: "inode/directory",
        };
    }

    if let Some(found) = exact_name_match(name) {
        return found;
    }

    let lower = name.to_ascii_lowercase();
    if let Some(found) = compound_suffix_match(&lower) {
        return found;
    }

    if let Some(found) = extension_match(&lower) {
        return found;
    }

    if let Some(found) = dotfile_match(name) {
        return found;
    }

    FileTypeInfo {
        icon: FileIcon::GenericFile,
        mime: "application/octet-stream",
    }
}

/// Convenience wrapper for a non-directory path.
#[allow(dead_code)] // Shared resolver helper; used by tests and future callers.
pub fn resolve_file(path: &str) -> FileTypeInfo {
    resolve_path(path, false, false)
}

fn directory_icon(name: &str, expanded: bool) -> FileIcon {
    let lower = name.to_ascii_lowercase();
    match lower.as_str() {
        "node_modules" => FileIcon::FolderNodeModules,
        ".git" => FileIcon::FolderGit,
        ".github" => FileIcon::FolderGithub,
        "src" | "lib" | "app" | "crates" | "packages" => FileIcon::FolderSource,
        "test" | "tests" | "__tests__" | "spec" | "specs" => FileIcon::FolderTests,
        _ if expanded => FileIcon::FolderExpanded,
        _ => FileIcon::FolderCollapsed,
    }
}

fn exact_name_match(name: &str) -> Option<FileTypeInfo> {
    let (icon, mime) = match name {
        "Dockerfile" | "Containerfile" | ".dockerignore" => (FileIcon::Docker, "text/x-dockerfile"),
        "docker-compose.yml" | "docker-compose.yaml" | "compose.yml" | "compose.yaml" => {
            (FileIcon::Docker, "application/yaml")
        }
        "Makefile" | "makefile" | "GNUmakefile" | "Justfile" | "justfile" | "Procfile"
        | "Podfile" | "CMakeLists.txt" => (FileIcon::Config, "text/plain"),
        "Cargo.toml" => (FileIcon::Toml, "application/toml"),
        "Cargo.lock" => (FileIcon::Lock, "application/toml"),
        "package.json" => (FileIcon::Json, "application/json"),
        "package-lock.json" => (FileIcon::Lock, "application/json"),
        "pnpm-lock.yaml" => (FileIcon::Lock, "application/yaml"),
        "yarn.lock" | "Pipfile.lock" | "poetry.lock" | "composer.lock" | "flake.lock" => {
            (FileIcon::Lock, "text/plain")
        }
        ".gitignore" | ".gitattributes" | ".gitmodules" => (FileIcon::Git, "text/plain"),
        ".editorconfig" | ".gitconfig" | ".vimrc" => (FileIcon::Config, "text/plain"),
        ".env" => (FileIcon::Config, "text/plain"),
        ".bashrc" | ".zshrc" | ".bash_profile" | ".zprofile" | ".profile" | ".kshrc" => {
            (FileIcon::Shell, "text/x-shellscript")
        }
        "LICENSE" | "LICENCE" | "COPYING" | "NOTICE" | "LICENSE-MIT" | "LICENSE-APACHE" => {
            (FileIcon::License, "text/plain")
        }
        "README" => (FileIcon::Markdown, "text/markdown"),
        _ => return None,
    };
    Some(FileTypeInfo { icon, mime })
}

fn compound_suffix_match(lower: &str) -> Option<FileTypeInfo> {
    let found = if lower.ends_with(".d.ts") {
        (FileIcon::TypeScript, "text/typescript")
    } else if lower.ends_with(".rs.in") {
        (FileIcon::Rust, "text/x-rust")
    } else if lower.ends_with(".tar.gz") {
        (FileIcon::Archive, "application/gzip")
    } else if lower.ends_with(".tar.bz2") {
        (FileIcon::Archive, "application/x-bzip2")
    } else if lower.ends_with(".tar.xz") {
        (FileIcon::Archive, "application/x-xz")
    } else if lower.ends_with(".tar.zst") {
        (FileIcon::Archive, "application/zstd")
    } else if (lower.starts_with("docker-compose.") || lower.starts_with("compose."))
        && (lower.ends_with(".yml") || lower.ends_with(".yaml"))
    {
        (FileIcon::Docker, "application/yaml")
    } else if lower.starts_with("dockerfile.") || lower.starts_with("containerfile.") {
        (FileIcon::Docker, "text/x-dockerfile")
    } else {
        return None;
    };
    Some(FileTypeInfo {
        icon: found.0,
        mime: found.1,
    })
}

fn extension_match(lower: &str) -> Option<FileTypeInfo> {
    let (stem, extension) = lower.rsplit_once('.')?;
    if stem.is_empty() || extension.is_empty() {
        return None;
    }
    let (mime, icon) = suffix_table(extension)?;
    let icon = icon.unwrap_or_else(|| category_icon_for_mime(mime));
    Some(FileTypeInfo { icon, mime })
}

fn dotfile_match(name: &str) -> Option<FileTypeInfo> {
    if name.starts_with(".env.") {
        return Some(FileTypeInfo {
            icon: FileIcon::Config,
            mime: "text/plain",
        });
    }
    None
}

/// The single extension/suffix table. A `None` icon means the MIME family
/// decides the icon (step 3 of the precedence chain).
fn suffix_table(extension: &str) -> Option<(&'static str, Option<FileIcon>)> {
    let specific = |mime, icon| Some((mime, Some(icon)));
    match extension {
        "rs" => specific("text/x-rust", FileIcon::Rust),
        "ts" | "tsx" | "mts" | "cts" => specific("text/typescript", FileIcon::TypeScript),
        "js" | "jsx" | "mjs" | "cjs" => specific("text/javascript", FileIcon::JavaScript),
        "json" | "jsonc" | "json5" => specific("application/json", FileIcon::Json),
        "toml" => specific("application/toml", FileIcon::Toml),
        "yaml" | "yml" => specific("application/yaml", FileIcon::Yaml),
        "md" | "markdown" | "mdx" => specific("text/markdown", FileIcon::Markdown),
        "py" | "pyi" | "pyw" => specific("text/x-python", FileIcon::Python),
        "go" => specific("text/x-go", FileIcon::Go),
        "c" | "h" => specific("text/x-c", FileIcon::C),
        "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" => specific("text/x-c++", FileIcon::Cpp),
        "sh" | "bash" | "zsh" | "fish" | "ksh" => specific("text/x-shellscript", FileIcon::Shell),
        "sql" => specific("application/sql", FileIcon::Sql),
        "html" | "htm" | "xhtml" => specific("text/html", FileIcon::Html),
        "css" => specific("text/css", FileIcon::Css),
        "scss" => specific("text/x-scss", FileIcon::Css),
        "sass" => specific("text/x-sass", FileIcon::Css),
        "less" => specific("text/x-less", FileIcon::Css),
        "lock" => specific("text/plain", FileIcon::Lock),
        "png" => specific("image/png", FileIcon::Image),
        "jpg" | "jpeg" => specific("image/jpeg", FileIcon::Image),
        "gif" => specific("image/gif", FileIcon::Image),
        "svg" => specific("image/svg+xml", FileIcon::Image),
        "webp" => specific("image/webp", FileIcon::Image),
        "bmp" => specific("image/bmp", FileIcon::Image),
        "ico" => specific("image/x-icon", FileIcon::Image),
        "tif" | "tiff" => specific("image/tiff", FileIcon::Image),
        "avif" => specific("image/avif", FileIcon::Image),
        "mp3" => specific("audio/mpeg", FileIcon::Audio),
        "wav" => specific("audio/wav", FileIcon::Audio),
        "flac" => specific("audio/flac", FileIcon::Audio),
        "ogg" => specific("audio/ogg", FileIcon::Audio),
        "m4a" => specific("audio/mp4", FileIcon::Audio),
        "mp4" => specific("video/mp4", FileIcon::Video),
        "webm" => specific("video/webm", FileIcon::Video),
        "mov" => specific("video/quicktime", FileIcon::Video),
        "pdf" => specific("application/pdf", FileIcon::Pdf),
        "txt" | "text" => specific("text/plain", FileIcon::Document),
        "rst" => specific("text/x-rst", FileIcon::Document),
        "xml" => specific("application/xml", FileIcon::Document),
        "ini" | "cfg" | "conf" | "properties" | "env" => specific("text/plain", FileIcon::Config),
        // MIME-only families: the icon comes from `category_icon_for_mime`.
        "heic" | "heif" => Some(("image/heic", None)),
        "aac" => Some(("audio/aac", None)),
        "mkv" => Some(("video/x-matroska", None)),
        "avi" => Some(("video/x-msvideo", None)),
        "zip" => Some(("application/zip", None)),
        "gz" | "gzip" | "tgz" => Some(("application/gzip", None)),
        "tar" => Some(("application/x-tar", None)),
        "bz2" => Some(("application/x-bzip2", None)),
        "xz" => Some(("application/x-xz", None)),
        "7z" => Some(("application/x-7z-compressed", None)),
        "rar" => Some(("application/vnd.rar", None)),
        "zst" => Some(("application/zstd", None)),
        "csv" => Some(("text/csv", None)),
        "tsv" => Some(("text/tab-separated-values", None)),
        "log" => Some(("text/plain", None)),
        "tex" => Some(("text/x-tex", None)),
        "wasm" => Some(("application/wasm", None)),
        _ => None,
    }
}

fn category_icon_for_mime(mime: &str) -> FileIcon {
    if mime.starts_with("image/") {
        FileIcon::Image
    } else if mime.starts_with("audio/") {
        FileIcon::Audio
    } else if mime.starts_with("video/") {
        FileIcon::Video
    } else if mime == "application/pdf" {
        FileIcon::Pdf
    } else if is_archive_mime(mime) {
        FileIcon::Archive
    } else if mime.starts_with("text/") {
        FileIcon::Document
    } else {
        FileIcon::GenericFile
    }
}

fn is_archive_mime(mime: &str) -> bool {
    matches!(
        mime,
        "application/zip"
            | "application/gzip"
            | "application/x-tar"
            | "application/x-bzip2"
            | "application/x-xz"
            | "application/x-7z-compressed"
            | "application/vnd.rar"
            | "application/zstd"
    ) || mime.contains("archive")
        || mime.contains("compressed")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn icon(path: &str) -> FileIcon {
        resolve_file(path).icon
    }

    fn mime(path: &str) -> &'static str {
        resolve_file(path).mime
    }

    #[test]
    fn exact_filenames_take_precedence_over_extensions() {
        assert_eq!(icon("Dockerfile"), FileIcon::Docker);
        assert_eq!(icon("Containerfile"), FileIcon::Docker);
        assert_eq!(icon("Makefile"), FileIcon::Config);
        assert_eq!(icon("Cargo.toml"), FileIcon::Toml);
        assert_eq!(icon("Cargo.lock"), FileIcon::Lock);
        assert_eq!(icon("package.json"), FileIcon::Json);
        assert_eq!(icon("docker-compose.yml"), FileIcon::Docker);
        assert_eq!(icon("docker-compose.prod.yaml"), FileIcon::Docker);
        assert_eq!(icon("README"), FileIcon::Markdown);
        assert_eq!(icon("LICENSE"), FileIcon::License);
        assert_eq!(icon(".gitignore"), FileIcon::Git);
        assert_eq!(icon(".gitattributes"), FileIcon::Git);
        assert_eq!(icon(".editorconfig"), FileIcon::Config);
        assert_eq!(icon("web/docker-compose.yml"), FileIcon::Docker);
    }

    #[test]
    fn extensions_are_case_insensitive_and_compound_suffixes_resolve() {
        assert_eq!(icon("src/main.RS"), FileIcon::Rust);
        assert_eq!(icon("build/script.rs.in"), FileIcon::Rust);
        assert_eq!(icon("app/index.TSX"), FileIcon::TypeScript);
        assert_eq!(icon("types/index.d.ts"), FileIcon::TypeScript);
        assert_eq!(icon("assets/logo.PNG"), FileIcon::Image);
        assert_eq!(icon("archive.tar.gz"), FileIcon::Archive);
        assert_eq!(icon("archive.tar.xz"), FileIcon::Archive);
        assert_eq!(icon("README.MD"), FileIcon::Markdown);
    }

    #[test]
    fn dotfiles_without_extensions_do_not_get_bogus_extension_matches() {
        assert_eq!(icon(".bashrc"), FileIcon::Shell);
        assert_eq!(icon(".gitignore"), FileIcon::Git);
        assert_eq!(icon(".env.local"), FileIcon::Config);
        assert_eq!(icon(".unknown-dotfile"), FileIcon::GenericFile);
        assert_eq!(mime(".unknown-dotfile"), "application/octet-stream");
    }

    #[test]
    fn mime_types_are_inferred_from_the_path_table() {
        assert_eq!(mime("src/main.rs"), "text/x-rust");
        assert_eq!(mime("Cargo.toml"), "application/toml");
        assert_eq!(mime("package.json"), "application/json");
        assert_eq!(mime("config/ci.yml"), "application/yaml");
        assert_eq!(mime("logo.png"), "image/png");
        assert_eq!(mime("doc.pdf"), "application/pdf");
        assert_eq!(mime("archive.zip"), "application/zip");
        assert_eq!(mime("unknown.xyz"), "application/octet-stream");
    }

    #[test]
    fn mime_family_fallback_selects_a_sensible_family_icon() {
        assert_eq!(
            resolve_file("photo.heic"),
            FileTypeInfo {
                icon: FileIcon::Image,
                mime: "image/heic"
            }
        );
        assert_eq!(
            resolve_file("song.aac"),
            FileTypeInfo {
                icon: FileIcon::Audio,
                mime: "audio/aac"
            }
        );
        assert_eq!(
            resolve_file("clip.mkv"),
            FileTypeInfo {
                icon: FileIcon::Video,
                mime: "video/x-matroska"
            }
        );
        assert_eq!(
            resolve_file("bundle.rar"),
            FileTypeInfo {
                icon: FileIcon::Archive,
                mime: "application/vnd.rar"
            }
        );
        assert_eq!(
            resolve_file("data.csv"),
            FileTypeInfo {
                icon: FileIcon::Document,
                mime: "text/csv"
            }
        );
    }

    #[test]
    fn directories_use_collapsed_expanded_and_named_icons() {
        assert_eq!(
            resolve_path("src", true, false),
            FileTypeInfo {
                icon: FileIcon::FolderSource,
                mime: "inode/directory"
            }
        );
        assert_eq!(
            resolve_path("plain", true, false).icon,
            FileIcon::FolderCollapsed
        );
        assert_eq!(
            resolve_path("plain", true, true).icon,
            FileIcon::FolderExpanded
        );
        assert_eq!(
            resolve_path("node_modules", true, false).icon,
            FileIcon::FolderNodeModules
        );
        assert_eq!(resolve_path(".git", true, true).icon, FileIcon::FolderGit);
        assert_eq!(
            resolve_path(".github", true, false).icon,
            FileIcon::FolderGithub
        );
        assert_eq!(
            resolve_path("tests", true, true).icon,
            FileIcon::FolderTests
        );
        assert_eq!(icon("plain/child.rs"), FileIcon::Rust);
    }

    #[test]
    fn representative_paths_resolve_as_expected() {
        assert_eq!(icon("src/main.rs"), FileIcon::Rust);
        assert_eq!(icon("Cargo.toml"), FileIcon::Toml);
        assert_eq!(icon("Dockerfile"), FileIcon::Docker);
        assert_eq!(icon("README.md"), FileIcon::Markdown);
        assert_eq!(icon("assets/logo.png"), FileIcon::Image);
        assert_eq!(icon("archive.tar.gz"), FileIcon::Archive);
        assert_eq!(icon("unknown.xyz"), FileIcon::GenericFile);
    }

    #[test]
    fn every_icon_key_is_unique_and_has_an_asset() {
        let mut keys = std::collections::HashSet::new();
        for &icon in FileIcon::ALL {
            assert!(keys.insert(icon.key()), "duplicate icon key for {icon:?}");
            assert!(icon.asset_path().starts_with("icons/file_icons/"));
            assert!(icon.asset_path().ends_with(".svg"));
        }
    }

    #[test]
    fn fallback_glyphs_and_directory_predicate_match_the_icon_kind() {
        assert_eq!(FileIcon::FolderCollapsed.fallback_glyph(), FOLDER_GLYPH);
        assert_eq!(FileIcon::GenericFile.fallback_glyph(), FILE_GLYPH);
        assert!(FileIcon::FolderExpanded.is_directory());
        assert!(!FileIcon::Rust.is_directory());
        assert_eq!(crate::components::disclosure_glyph(true), "▸");
    }
}
