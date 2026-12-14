//! Whole-file Tree-sitter syntax highlighting for the read-only file viewer.
//!
//! Language detection, capture-to-class mapping and the byte-range to
//! per-line span conversion are pure and unit-tested. Highlighting runs off the
//! UI thread (see [`crate::file_view`] and `ClientState`), and the resulting
//! [`SyntaxSpan`]s are cached by repo, path and content hash so a repaint never
//! re-parses a document.

use std::collections::HashMap;
use std::sync::LazyLock;

use tree_sitter::Language as TreeSitterLanguage;
use tree_sitter_highlight::{HighlightConfiguration, HighlightEvent, Highlighter};

/// A semantic syntax token class. Views map these to `theme.syntax`, never to
/// literal colours.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SyntaxClass {
    Plain,
    Keyword,
    String,
    Number,
    Comment,
    TypeName,
    Function,
    Key,
    Punctuation,
}

/// One highlighted run on a single document line, in byte offsets into that
/// line's text. Spans are purely visual and never change the raw source.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SyntaxSpan {
    pub start: usize,
    pub end: usize,
    pub class: SyntaxClass,
}

/// A supported/recognized file language. Unknown files stay plain text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FileLanguage {
    Rust,
    Toml,
    Markdown,
    Json,
    TypeScript,
    JavaScript,
    Python,
    Go,
    C,
    Cpp,
    Java,
    Shell,
    Yaml,
    Sql,
    #[default]
    Plain,
}

impl FileLanguage {
    /// Detect the language from a repo-relative path (extension and well-known
    /// filenames). Never reads the filesystem.
    pub fn detect(path: &str) -> Self {
        let name = path.rsplit('/').next().unwrap_or(path);
        let lower = name.to_ascii_lowercase();
        match lower.as_str() {
            "cargo.lock" | "rust-toolchain" | "rust-toolchain.toml" => return Self::Toml,
            ".bashrc" | ".bash_profile" | ".profile" | ".zshrc" | ".zshenv" => {
                return Self::Shell;
            }
            _ => {}
        }
        let extension = lower.rsplit_once('.').map(|(_, extension)| extension);
        match extension {
            Some("rs") => Self::Rust,
            Some("toml") => Self::Toml,
            Some("md" | "markdown" | "mdx") => Self::Markdown,
            Some("json" | "jsonc") => Self::Json,
            Some("ts" | "tsx" | "mts" | "cts") => Self::TypeScript,
            Some("js" | "jsx" | "mjs" | "cjs") => Self::JavaScript,
            Some("py" | "pyi" | "pyw") => Self::Python,
            Some("go") => Self::Go,
            Some("c" | "h") => Self::C,
            Some("cc" | "cpp" | "cxx" | "c++" | "hpp" | "hxx" | "hh") => Self::Cpp,
            Some("java") => Self::Java,
            Some("sh" | "bash" | "zsh") => Self::Shell,
            Some("yml" | "yaml") => Self::Yaml,
            Some("sql") => Self::Sql,
            _ => Self::Plain,
        }
    }

    /// The human-readable language label shown in the viewer header.
    pub fn label(self) -> &'static str {
        match self {
            Self::Rust => "Rust",
            Self::Toml => "TOML",
            Self::Markdown => "Markdown",
            Self::Json => "JSON",
            Self::TypeScript => "TypeScript",
            Self::JavaScript => "JavaScript",
            Self::Python => "Python",
            Self::Go => "Go",
            Self::C => "C",
            Self::Cpp => "C++",
            Self::Java => "Java",
            Self::Shell => "Shell",
            Self::Yaml => "YAML",
            Self::Sql => "SQL",
            Self::Plain => "Plain text",
        }
    }
}

/// Recognized highlight capture names, in matching precedence order (more
/// specific names first). Each maps directly to a semantic class.
const RECOGNIZED: &[(&str, SyntaxClass)] = &[
    ("comment.documentation", SyntaxClass::Comment),
    ("comment", SyntaxClass::Comment),
    ("string.escape", SyntaxClass::String),
    ("string.regexp", SyntaxClass::String),
    ("string.special", SyntaxClass::String),
    ("string", SyntaxClass::String),
    ("number", SyntaxClass::Number),
    ("float", SyntaxClass::Number),
    ("constant.builtin", SyntaxClass::Number),
    ("constant", SyntaxClass::Number),
    ("boolean", SyntaxClass::Keyword),
    ("keyword", SyntaxClass::Keyword),
    ("operator", SyntaxClass::Punctuation),
    ("punctuation.bracket", SyntaxClass::Punctuation),
    ("punctuation.delimiter", SyntaxClass::Punctuation),
    ("punctuation.special", SyntaxClass::Punctuation),
    ("punctuation", SyntaxClass::Punctuation),
    ("type", SyntaxClass::TypeName),
    ("type.builtin", SyntaxClass::TypeName),
    ("constructor", SyntaxClass::TypeName),
    ("module", SyntaxClass::TypeName),
    ("namespace", SyntaxClass::TypeName),
    ("function.builtin", SyntaxClass::Function),
    ("function.macro", SyntaxClass::Function),
    ("function.method", SyntaxClass::Function),
    ("function", SyntaxClass::Function),
    ("label", SyntaxClass::Function),
    ("property", SyntaxClass::Key),
    ("field", SyntaxClass::Key),
    ("attribute", SyntaxClass::Key),
    ("parameter", SyntaxClass::Key),
    ("variable.member", SyntaxClass::Key),
    ("variable.parameter", SyntaxClass::Key),
    ("key", SyntaxClass::Key),
    ("tag", SyntaxClass::Key),
    ("text.title", SyntaxClass::Key),
    ("text.emphasis", SyntaxClass::Keyword),
    ("text.strong", SyntaxClass::Keyword),
    ("text.literal", SyntaxClass::String),
    ("text.uri", SyntaxClass::Function),
    ("text.reference", SyntaxClass::Function),
    ("markup.heading", SyntaxClass::Key),
    ("markup.bold", SyntaxClass::Keyword),
    ("markup.italic", SyntaxClass::Keyword),
    ("markup.raw", SyntaxClass::String),
    ("markup.link", SyntaxClass::Function),
    ("markup.quote", SyntaxClass::Comment),
    ("markup.list", SyntaxClass::Punctuation),
    ("none", SyntaxClass::Plain),
];

fn class_for_highlight(highlight: usize) -> SyntaxClass {
    RECOGNIZED
        .get(highlight)
        .map(|(_, class)| *class)
        .unwrap_or(SyntaxClass::Plain)
}

struct SyntaxConfigs {
    by_language: HashMap<FileLanguage, HighlightConfiguration>,
    markdown_inline: Option<HighlightConfiguration>,
}

impl SyntaxConfigs {
    fn markdown_inline(&self) -> Option<&HighlightConfiguration> {
        self.markdown_inline.as_ref()
    }
}

static CONFIGS: LazyLock<SyntaxConfigs> = LazyLock::new(|| {
    let recognized: Vec<&str> = RECOGNIZED.iter().map(|(name, _)| *name).collect();
    let build = |language: TreeSitterLanguage,
                 name: &str,
                 highlights: &str,
                 injections: &str,
                 locals: &str| {
        let Ok(mut configuration) =
            HighlightConfiguration::new(language, name, highlights, injections, locals)
        else {
            return None;
        };
        configuration.configure(&recognized);
        Some(configuration)
    };

    let mut by_language = HashMap::new();
    let entries: [(FileLanguage, Option<HighlightConfiguration>); 14] = [
        (
            FileLanguage::Rust,
            build(
                tree_sitter_rust::LANGUAGE.into(),
                "rust",
                tree_sitter_rust::HIGHLIGHTS_QUERY,
                "",
                "",
            ),
        ),
        (
            FileLanguage::Toml,
            build(
                tree_sitter_toml_ng::LANGUAGE.into(),
                "toml",
                tree_sitter_toml_ng::HIGHLIGHTS_QUERY,
                "",
                "",
            ),
        ),
        (
            FileLanguage::Markdown,
            build(
                tree_sitter_md::LANGUAGE.into(),
                "markdown",
                tree_sitter_md::HIGHLIGHT_QUERY_BLOCK,
                "",
                "",
            ),
        ),
        (
            FileLanguage::Json,
            build(
                tree_sitter_json::LANGUAGE.into(),
                "json",
                tree_sitter_json::HIGHLIGHTS_QUERY,
                "",
                "",
            ),
        ),
        (
            FileLanguage::TypeScript,
            build(
                tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
                "typescript",
                tree_sitter_typescript::HIGHLIGHTS_QUERY,
                "",
                tree_sitter_typescript::LOCALS_QUERY,
            ),
        ),
        (
            FileLanguage::JavaScript,
            build(
                tree_sitter_javascript::LANGUAGE.into(),
                "javascript",
                tree_sitter_javascript::HIGHLIGHT_QUERY,
                "",
                tree_sitter_javascript::LOCALS_QUERY,
            ),
        ),
        (
            FileLanguage::Python,
            build(
                tree_sitter_python::LANGUAGE.into(),
                "python",
                tree_sitter_python::HIGHLIGHTS_QUERY,
                "",
                "",
            ),
        ),
        (
            FileLanguage::Go,
            build(
                tree_sitter_go::LANGUAGE.into(),
                "go",
                tree_sitter_go::HIGHLIGHTS_QUERY,
                "",
                "",
            ),
        ),
        (
            FileLanguage::C,
            build(
                tree_sitter_c::LANGUAGE.into(),
                "c",
                tree_sitter_c::HIGHLIGHT_QUERY,
                "",
                "",
            ),
        ),
        (
            FileLanguage::Cpp,
            build(
                tree_sitter_cpp::LANGUAGE.into(),
                "cpp",
                tree_sitter_cpp::HIGHLIGHT_QUERY,
                "",
                "",
            ),
        ),
        (
            FileLanguage::Java,
            build(
                tree_sitter_java::LANGUAGE.into(),
                "java",
                tree_sitter_java::HIGHLIGHTS_QUERY,
                "",
                "",
            ),
        ),
        (
            FileLanguage::Shell,
            build(
                tree_sitter_bash::LANGUAGE.into(),
                "bash",
                tree_sitter_bash::HIGHLIGHT_QUERY,
                "",
                "",
            ),
        ),
        (
            FileLanguage::Yaml,
            build(
                tree_sitter_yaml::LANGUAGE.into(),
                "yaml",
                tree_sitter_yaml::HIGHLIGHTS_QUERY,
                "",
                "",
            ),
        ),
        (
            FileLanguage::Sql,
            build(
                tree_sitter_sequel::LANGUAGE.into(),
                "sql",
                tree_sitter_sequel::HIGHLIGHTS_QUERY,
                "",
                "",
            ),
        ),
    ];
    for (language, configuration) in entries {
        if let Some(configuration) = configuration {
            by_language.insert(language, configuration);
        }
    }
    let markdown_inline = build(
        tree_sitter_md::INLINE_LANGUAGE.into(),
        "markdown_inline",
        tree_sitter_md::HIGHLIGHT_QUERY_INLINE,
        "",
        "",
    );
    SyntaxConfigs {
        by_language,
        markdown_inline,
    }
});

/// Highlight `source` into per-line spans matching [`crate::document::Document::from_text`]
/// rows. Unknown languages and parse/query failures return empty per-line span
/// lists, which paints as plain monospace without hiding any text.
pub fn highlight_lines(language: FileLanguage, source: &str) -> Vec<Vec<SyntaxSpan>> {
    let line_count = source.split('\n').count();
    let mut lines = vec![Vec::new(); line_count];
    if language == FileLanguage::Plain || source.is_empty() {
        return lines;
    }
    let Some(configuration) = CONFIGS.by_language.get(&language) else {
        return lines;
    };

    let mut raw_spans = collect_spans(configuration, source);
    if language == FileLanguage::Markdown {
        // Markdown block highlighting paints structure (headings, markers);
        // the inline grammar paints code spans, emphasis and links. The block
        // injection query is intentionally not used so this stays dependency-
        // free across nested language grammars.
        if let Some(inline) = CONFIGS.markdown_inline() {
            raw_spans.extend(collect_spans(inline, source));
        }
        raw_spans.sort_by(|left, right| {
            left.0
                .cmp(&right.0)
                .then_with(|| right.1.cmp(&left.1))
                .then_with(|| left.2.cmp(&right.2))
        });
    }
    if raw_spans.is_empty() {
        return lines;
    }

    // Match Document::from_text: split on '\n' and strip a trailing '\r' from
    // each line's displayed text.
    let mut line_ranges: Vec<(usize, usize)> = Vec::with_capacity(line_count);
    let mut start = 0usize;
    for part in source.split('\n') {
        let raw_end = start + part.len();
        let content_end = if part.ends_with('\r') {
            raw_end.saturating_sub(1)
        } else {
            raw_end
        };
        line_ranges.push((start, content_end));
        start = raw_end.saturating_add(1);
    }

    let mut cursor = 0usize;
    for (line_index, (line_start, line_end)) in line_ranges.iter().copied().enumerate() {
        while cursor < raw_spans.len() && raw_spans[cursor].1 <= line_start {
            cursor += 1;
        }
        let Some(line_text) = source.get(line_start..line_end) else {
            continue;
        };
        let mut span_index = cursor;
        while span_index < raw_spans.len() && raw_spans[span_index].0 < line_end {
            let (span_start, span_end, class) = raw_spans[span_index];
            let lo = span_start.max(line_start).saturating_sub(line_start);
            let hi = span_end.min(line_end).saturating_sub(line_start);
            let start = snap_down(line_text, lo.min(line_text.len()));
            let end = snap_down(line_text, hi.min(line_text.len()));
            if start < end {
                lines[line_index].push(SyntaxSpan { start, end, class });
            }
            span_index += 1;
        }
    }
    lines
}

fn collect_spans(
    configuration: &HighlightConfiguration,
    source: &str,
) -> Vec<(usize, usize, SyntaxClass)> {
    let mut highlighter = Highlighter::new();
    let events = highlighter.highlight(configuration, source.as_bytes(), None, |_name| None);
    let Ok(events) = events else {
        return Vec::new();
    };
    let mut raw_spans = Vec::new();
    let mut stack: Vec<SyntaxClass> = Vec::new();
    for event in events {
        let Ok(event) = event else {
            break;
        };
        match event {
            HighlightEvent::HighlightStart(highlight) => {
                stack.push(class_for_highlight(highlight.0));
            }
            HighlightEvent::HighlightEnd => {
                stack.pop();
            }
            HighlightEvent::Source { start, end } => {
                let Some(class) = stack.last().copied() else {
                    continue;
                };
                if class != SyntaxClass::Plain && start < end {
                    raw_spans.push((start, end, class));
                }
            }
        }
    }
    raw_spans
}

fn snap_down(text: &str, byte: usize) -> usize {
    let mut byte = byte.min(text.len());
    while byte > 0 && !text.is_char_boundary(byte) {
        byte -= 1;
    }
    byte
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn languages_are_detected_from_extensions_and_filenames() {
        let cases = [
            ("src/lib.rs", FileLanguage::Rust),
            ("Cargo.toml", FileLanguage::Toml),
            ("README.md", FileLanguage::Markdown),
            ("package.json", FileLanguage::Json),
            ("app.ts", FileLanguage::TypeScript),
            ("view.tsx", FileLanguage::TypeScript),
            ("main.js", FileLanguage::JavaScript),
            ("tool.py", FileLanguage::Python),
            ("main.go", FileLanguage::Go),
            ("lib.c", FileLanguage::C),
            ("lib.h", FileLanguage::C),
            ("lib.cpp", FileLanguage::Cpp),
            ("lib.hpp", FileLanguage::Cpp),
            ("Main.java", FileLanguage::Java),
            ("run.sh", FileLanguage::Shell),
            (".bashrc", FileLanguage::Shell),
            ("config.yaml", FileLanguage::Yaml),
            ("config.yml", FileLanguage::Yaml),
            ("schema.sql", FileLanguage::Sql),
            ("notes.unknown", FileLanguage::Plain),
            ("LICENSE", FileLanguage::Plain),
        ];
        for (path, expected) in cases {
            assert_eq!(FileLanguage::detect(path), expected, "{path}");
        }
        assert_eq!(FileLanguage::Rust.label(), "Rust");
        assert_eq!(FileLanguage::Plain.label(), "Plain text");
    }

    #[test]
    fn rust_highlights_keywords_strings_comments_and_multi_line_blocks() {
        let source = "fn main() {\n    /* alpha\n       beta */\n    let s = \"hi\";\n}\n";
        let lines = highlight_lines(FileLanguage::Rust, source);
        assert_eq!(lines.len(), 6);
        assert!(lines[0]
            .iter()
            .any(|span| span.class == SyntaxClass::Keyword));
        assert!(lines[1]
            .iter()
            .any(|span| span.class == SyntaxClass::Comment));
        assert!(lines[2]
            .iter()
            .any(|span| span.class == SyntaxClass::Comment));
        assert!(lines[3]
            .iter()
            .any(|span| span.class == SyntaxClass::String));
        for (text, spans) in source.split('\n').zip(lines.iter()) {
            for span in spans {
                assert!(span.start < span.end);
                assert!(span.end <= text.len());
                assert!(text.is_char_boundary(span.start));
                assert!(text.is_char_boundary(span.end));
            }
        }
    }

    #[test]
    fn python_triple_quoted_strings_highlight_across_rows() {
        let source = "def run():\n    text = \"\"\"first\nsecond\"\"\"\n    return text\n";
        let lines = highlight_lines(FileLanguage::Python, source);
        assert!(lines[1]
            .iter()
            .any(|span| span.class == SyntaxClass::String));
        assert!(lines[2]
            .iter()
            .any(|span| span.class == SyntaxClass::String));
    }

    #[test]
    fn markdown_headings_and_inline_code_are_classified() {
        let source = "# Title\n\nUse `code` and **bold**.\n";
        let lines = highlight_lines(FileLanguage::Markdown, source);
        assert!(lines[0].iter().any(|span| span.class == SyntaxClass::Key));
        let third = &lines[2];
        assert!(
            third.iter().any(|span| span.class == SyntaxClass::String),
            "third spans: {third:?}"
        );
    }

    #[test]
    fn every_supported_grammar_highlights_without_panicking_and_plain_is_empty() {
        let samples = [
            (FileLanguage::Rust, "fn main() { let x = 1; }"),
            (FileLanguage::Toml, "a = 1\n[s]\nb = \"x\""),
            (FileLanguage::Markdown, "# Hi\n\n`code`"),
            (FileLanguage::Json, "{\"a\": 1}"),
            (FileLanguage::TypeScript, "const x: number = 1;"),
            (FileLanguage::JavaScript, "const x = 1;"),
            (FileLanguage::Python, "x = 1"),
            (FileLanguage::Go, "package main\nfunc main() {}"),
            (FileLanguage::C, "int main(void) { return 0; }"),
            (FileLanguage::Cpp, "class A { public: int x; };"),
            (FileLanguage::Java, "class A { int x = 1; }"),
            (FileLanguage::Shell, "echo \"hi\""),
            (FileLanguage::Yaml, "key: value\n"),
            (FileLanguage::Sql, "SELECT * FROM t;"),
        ];
        for (language, source) in samples {
            let lines = highlight_lines(language, source);
            assert_eq!(lines.len(), source.split('\n').count());
            assert!(
                lines.iter().any(|spans| !spans.is_empty()),
                "{language:?} produced no highlighted spans"
            );
        }
        let plain = highlight_lines(FileLanguage::Plain, "fn main() {}");
        assert!(plain.iter().all(Vec::is_empty));
    }

    #[test]
    fn malformed_source_falls_back_without_losing_lines_or_text() {
        let source = "fn broken( {\n  unclosed \"string\n";
        let lines = highlight_lines(FileLanguage::Rust, source);
        assert_eq!(lines.len(), 3);
        for spans in &lines {
            for span in spans {
                assert!(span.start < span.end);
            }
        }
    }
}
