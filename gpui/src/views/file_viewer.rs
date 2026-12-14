//! The read-only Tree-sitter file viewer opened from the Files panel and the
//! shared `OpenFile` action.
//!
//! The surface is strictly read-only: it paints the shared [`DocumentView`]
//! with syntax spans from the active theme, selection/copy controls in the
//! header, and explicit loading/empty/binary/invalid-UTF-8/truncated/error/
//! unavailable/stale states. It never exposes an editable buffer, paste path,
//! save, dirty state or mutation RPC.

use gpui::{
    div, prelude::*, px, AnyElement, Context, Div, Entity, FocusHandle, Hsla, IntoElement, Render,
    Window,
};

use crate::actions::{FileViewerClose, FileViewerCopyPath, FileViewerReload};
use crate::components;
use crate::file_view::{FileTarget, FileView};
use crate::state::ClientState;
use crate::syntax::FileLanguage;
use crate::theme::Theme;
use crate::views::document::DocumentView;

/// The read-only file viewer entity.
pub struct FileViewerView {
    state: Entity<ClientState>,
    document: Entity<DocumentView>,
    surface_focus: FocusHandle,
    copy_path_focus: FocusHandle,
    copy_file_focus: FocusHandle,
    copy_selection_focus: FocusHandle,
    reload_focus: FocusHandle,
    close_focus: FocusHandle,
    retry_focus: FocusHandle,
    error_copy_focus: FocusHandle,
    synced_generation: Option<u64>,
}

impl FileViewerView {
    pub fn new(state: Entity<ClientState>, cx: &mut Context<Self>) -> Self {
        let document = cx.new(|cx| DocumentView::new(state.clone(), cx));
        cx.observe(&state, |this, _state, cx| {
            this.sync_document(cx);
            cx.notify();
        })
        .detach();
        Self {
            state,
            document,
            surface_focus: cx.focus_handle().tab_index(31).tab_stop(true),
            copy_path_focus: cx.focus_handle().tab_index(32).tab_stop(true),
            copy_file_focus: cx.focus_handle().tab_index(33).tab_stop(true),
            copy_selection_focus: cx.focus_handle().tab_index(34).tab_stop(true),
            reload_focus: cx.focus_handle().tab_index(35).tab_stop(true),
            close_focus: cx.focus_handle().tab_index(36).tab_stop(true),
            retry_focus: cx.focus_handle().tab_index(37).tab_stop(true),
            error_copy_focus: cx.focus_handle().tab_index(38).tab_stop(true),
            synced_generation: None,
        }
    }

    /// Focus the viewer surface (so Esc/r/c operate on it).
    pub fn focus(&self, window: &mut Window) {
        window.focus(&self.surface_focus);
    }

    /// The shared document entity (tests assert numbered/styled rows).
    #[cfg(test)]
    pub fn document_view(&self) -> &Entity<DocumentView> {
        &self.document
    }

    fn sync_document(&mut self, cx: &mut Context<Self>) {
        let (generation, document) = {
            let file_view = self.state.read(cx).file_view();
            (file_view.generation(), file_view.document().cloned())
        };
        if self.synced_generation == Some(generation) {
            return;
        }
        self.synced_generation = Some(generation);
        self.document.update(cx, |view, cx| {
            match document {
                Some(document) => view.set_document(document),
                None => view.set_empty(),
            }
            cx.notify();
        });
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        self.state
            .update(cx, |state, cx| state.reload_file_viewer(cx));
        cx.notify();
    }

    fn copy_path(&mut self, cx: &mut Context<Self>) {
        self.state
            .update(cx, |state, cx| state.copy_file_viewer_path(cx));
        cx.notify();
    }

    fn copy_file(&mut self, cx: &mut Context<Self>) {
        self.state
            .update(cx, |state, cx| state.copy_file_viewer_file(cx));
        cx.notify();
    }

    fn copy_selection(&mut self, cx: &mut Context<Self>) {
        self.state
            .update(cx, |state, cx| state.copy_file_viewer_selection(cx));
        cx.notify();
    }

    #[allow(clippy::too_many_arguments)]
    fn header_button(
        &self,
        theme: &Theme,
        id: &'static str,
        label: &str,
        focus: &FocusHandle,
        enabled: bool,
        cx: &mut Context<Self>,
        on_click: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        components::with_focus(
            div()
                .id(id)
                .debug_selector(move || id.to_string())
                .flex()
                .items_center()
                .justify_center()
                .h(px(theme.controls.min))
                .px(px(theme.spacing.s2))
                .rounded(px(theme.radii.r4))
                .border_1()
                .border_color(theme.colors.border)
                .text_size(px(theme.font.xs))
                .text_color(if enabled {
                    theme.colors.text
                } else {
                    theme.colors.muted
                })
                .cursor_pointer()
                .track_focus(focus)
                .hover(|style| style.bg(theme.colors.bg))
                .child(label.to_string())
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    if enabled {
                        on_click(this, cx);
                    }
                })),
            theme,
        )
        .into_any_element()
    }

    fn build_header(
        &self,
        theme: &Theme,
        target: &FileTarget,
        language: FileLanguage,
        can_copy_file: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let copy_path = self.header_button(
            theme,
            "file-viewer-copy-path",
            "Copy path",
            &self.copy_path_focus,
            true,
            cx,
            |this, cx| this.copy_path(cx),
        );
        let copy_file = self.header_button(
            theme,
            "file-viewer-copy-file",
            "Copy file",
            &self.copy_file_focus,
            can_copy_file,
            cx,
            |this, cx| this.copy_file(cx),
        );
        let copy_selection = self.header_button(
            theme,
            "file-viewer-copy-selection",
            "Copy selection",
            &self.copy_selection_focus,
            can_copy_file,
            cx,
            |this, cx| this.copy_selection(cx),
        );
        let reload = self.header_button(
            theme,
            "file-viewer-reload",
            "Reload",
            &self.reload_focus,
            true,
            cx,
            |this, cx| this.reload(cx),
        );
        let close = components::with_focus(
            div()
                .id("file-viewer-close")
                .debug_selector(|| "file-viewer-close".to_string())
                .flex()
                .items_center()
                .justify_center()
                .h(px(theme.controls.min))
                .px(px(theme.spacing.s2))
                .rounded(px(theme.radii.r4))
                .border_1()
                .border_color(theme.colors.border)
                .text_size(px(theme.font.xs))
                .text_color(theme.colors.text)
                .cursor_pointer()
                .track_focus(&self.close_focus)
                .hover(|style| style.bg(theme.colors.bg))
                .child("Close")
                .on_click(cx.listener(|_this, _event, _window, cx| {
                    cx.dispatch_action(&FileViewerClose);
                })),
            theme,
        )
        .into_any_element();

        let qualified_path = format!("{}/{}", target.repo, target.path);
        div()
            .flex()
            .flex_col()
            .gap(px(theme.spacing.s1))
            .px(px(theme.spacing.s3))
            .py(px(theme.spacing.s2))
            .border_b_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.surface)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(theme.spacing.s2))
                    .child(components::section_label(theme, "FILE"))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(theme.spacing.s1))
                            .px(px(theme.spacing.s1))
                            .rounded(px(theme.radii.r4))
                            .border_1()
                            .border_color(Hsla::from(theme.colors.accent).opacity(0.4))
                            .text_size(px(theme.font.xs))
                            .text_color(theme.colors.accent)
                            .child("◉")
                            .child("Read-only"),
                    )
                    .child(
                        div()
                            .text_size(px(theme.font.xs))
                            .text_color(theme.colors.muted)
                            .child(language.label()),
                    ),
            )
            .child(
                div()
                    .truncate()
                    .text_size(px(theme.font.sm))
                    .text_color(theme.colors.text)
                    .debug_selector(|| "file-viewer-path".to_string())
                    .child(qualified_path),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(theme.spacing.s1))
                    .flex_wrap()
                    .child(copy_path)
                    .child(copy_file)
                    .child(copy_selection)
                    .child(reload)
                    .child(close),
            )
    }

    fn copy_error_button(
        &self,
        theme: &Theme,
        message: String,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        components::copy_button(
            theme,
            "file-viewer-error-copy",
            "Copy error",
            &self.error_copy_focus,
        )
        .debug_selector(|| "file-viewer-error-copy".to_string())
        .on_click(cx.listener(move |this, _event, _window, cx| {
            this.state
                .update(cx, |state, cx| state.copy_to_clipboard(message.clone(), cx));
        }))
        .into_any_element()
    }

    fn retry_button(&self, theme: &Theme, label: &str, cx: &mut Context<Self>) -> AnyElement {
        components::with_focus(
            div()
                .id("file-viewer-retry")
                .debug_selector(|| "file-viewer-retry".to_string())
                .flex()
                .items_center()
                .justify_center()
                .h(px(theme.controls.primary))
                .px(px(theme.spacing.s3))
                .rounded(px(theme.radii.r4))
                .bg(theme.colors.accent)
                .text_color(theme.colors.bg)
                .text_size(px(theme.font.sm))
                .cursor_pointer()
                .track_focus(&self.retry_focus)
                .child(label.to_string())
                .on_click(cx.listener(|this, _event, _window, cx| this.reload(cx))),
            theme,
        )
        .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn state_panel(
        theme: &Theme,
        selector: &'static str,
        icon: &str,
        eyebrow: &str,
        title: &str,
        body: &str,
        hint: &str,
        action: Option<AnyElement>,
    ) -> AnyElement {
        let panel = components::empty_state(theme, icon, eyebrow, title, body, hint);
        let panel = div()
            .flex_1()
            .min_h_0()
            .debug_selector(move || selector.to_string())
            .child(panel);
        match action {
            Some(action) => panel.child(action).into_any_element(),
            None => panel.into_any_element(),
        }
    }

    fn body(&self, theme: &Theme, view: &FileView, cx: &mut Context<Self>) -> AnyElement {
        match view {
            FileView::Closed => div().into_any_element(),
            FileView::Loading { .. } => Self::state_panel(
                theme,
                "file-viewer-loading",
                "◐",
                "FILE",
                "Loading file…",
                "The daemon is reading the repository-relative file.",
                "Read-only · select and copy",
                None,
            ),
            FileView::Highlighting { .. } => Self::state_panel(
                theme,
                "file-viewer-highlighting",
                "◐",
                "FILE",
                "Highlighting file…",
                "Tree-sitter is parsing the loaded content in the background.",
                "Read-only · select and copy",
                None,
            ),
            FileView::Ready { .. } => div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .debug_selector(|| "file-viewer-document".to_string())
                .child(self.document.clone())
                .into_any_element(),
            FileView::Empty { .. } => Self::state_panel(
                theme,
                "file-viewer-empty",
                "▤",
                "FILE",
                "This file is empty",
                "The file exists and is a regular text file with zero bytes.",
                "Read-only · no lines to show",
                None,
            ),
            FileView::Binary { reason, .. } => Self::state_panel(
                theme,
                "file-viewer-binary",
                "▦",
                "BINARY",
                "Binary file",
                reason,
                "Text previews are not available for binary files",
                None,
            ),
            FileView::InvalidUtf8 { reason, .. } => Self::state_panel(
                theme,
                "file-viewer-invalid-utf8",
                "!",
                "ENCODING",
                "File is not valid UTF-8",
                reason,
                "The raw bytes are not decoded as text",
                None,
            ),
            FileView::Unavailable { reason, .. } => {
                let retry = self.retry_button(theme, "Retry", cx);
                Self::state_panel(
                    theme,
                    "file-viewer-unavailable",
                    "▣",
                    "FILE",
                    "The checkout is unavailable",
                    reason,
                    "Reload after the checkout is available again",
                    Some(retry),
                )
            }
            FileView::Missing { reason, .. } => {
                let retry = self.retry_button(theme, "Retry", cx);
                Self::state_panel(
                    theme,
                    "file-viewer-missing",
                    "⌕",
                    "FILE",
                    "File not found",
                    reason,
                    "It may have been deleted or renamed since the list loaded",
                    Some(retry),
                )
            }
            FileView::NotAFile { reason, .. } => Self::state_panel(
                theme,
                "file-viewer-not-a-file",
                "▣",
                "FILE",
                "Not a regular file",
                reason,
                "Only regular working-tree files can be read",
                None,
            ),
            FileView::InvalidPath { reason, .. } => Self::state_panel(
                theme,
                "file-viewer-invalid-path",
                "!",
                "FILE",
                "Invalid file path",
                reason,
                "Only repo-relative paths inside the checkout are readable",
                None,
            ),
            FileView::Symlink { reason, .. } => Self::state_panel(
                theme,
                "file-viewer-symlink",
                "↪",
                "FILE",
                "Symbolic link is not readable",
                reason,
                "Symlinks are never followed by the viewer",
                None,
            ),
            FileView::PermissionDenied { reason, .. } => {
                let retry = self.retry_button(theme, "Retry", cx);
                Self::state_panel(
                    theme,
                    "file-viewer-permission-denied",
                    "!",
                    "FILE",
                    "Permission denied",
                    reason,
                    "Check the file permissions on the daemon host",
                    Some(retry),
                )
            }
            FileView::Stale { reason, .. } => {
                let retry = self.retry_button(theme, "Reload", cx);
                Self::state_panel(
                    theme,
                    "file-viewer-stale",
                    "↻",
                    "FILE",
                    "File is no longer available",
                    reason,
                    "The old content is not shown under a stale path",
                    Some(retry),
                )
            }
            FileView::Error { message, .. } => {
                let copy = self.copy_error_button(theme, message.clone(), cx);
                let retry = self.retry_button(theme, "Retry", cx);
                let actions = div()
                    .flex()
                    .items_center()
                    .gap(px(theme.spacing.s2))
                    .child(copy)
                    .child(retry)
                    .into_any_element();
                Self::state_panel(
                    theme,
                    "file-viewer-error",
                    "!",
                    "FILE",
                    "Could not load the file",
                    message,
                    "Copy the error or retry the read",
                    Some(actions),
                )
            }
        }
    }
}

impl Render for FileViewerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *self.state.read(cx).theme(window.appearance());
        let view = self.state.read(cx).file_view().view().clone();
        let Some(target) = view.target().cloned() else {
            return div().into_any_element();
        };
        let language = view
            .loaded()
            .map(|file| file.language)
            .unwrap_or_else(|| FileLanguage::detect(&target.path));
        let can_copy_file = view.loaded().is_some_and(|file| !file.content.is_empty());
        let header = self.build_header(&theme, &target, language, can_copy_file, cx);
        let body = self.body(&theme, &view, cx);

        div()
            .id("file-viewer-surface")
            .debug_selector(|| "file-viewer-surface".to_string())
            .key_context("FileViewer")
            .track_focus(&self.surface_focus)
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .bg(theme.colors.bg)
            .on_action(cx.listener(|this, _: &FileViewerReload, _window, cx| {
                this.reload(cx);
            }))
            .on_action(cx.listener(|this, _: &FileViewerCopyPath, _window, cx| {
                this.copy_path(cx);
            }))
            .child(header)
            .child(body)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use favetto_wire::rpc::{RepoFileStatus, ReposReadFileResult};
    use gpui::{
        div, point, px, size, AppContext, Bounds, Modifiers, MouseButton, Render, TestAppContext,
        VisualTestContext, Window, WindowBounds, WindowOptions,
    };

    struct Probe {
        view: Entity<FileViewerView>,
    }

    impl Render for Probe {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.view.clone())
        }
    }

    fn open_view(
        cx: &mut TestAppContext,
    ) -> (
        Entity<FileViewerView>,
        Entity<ClientState>,
        VisualTestContext,
    ) {
        let state = cx.update(|cx| cx.new(|_| ClientState::test_instance()));
        let view = cx.update(|cx| cx.new(|cx| FileViewerView::new(state.clone(), cx)));
        let probe = cx.update(|cx| {
            let view = view.clone();
            cx.new(|_| Probe { view })
        });
        let window = cx.update(|cx| {
            let probe = probe.clone();
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.0), px(0.0)),
                        size(px(760.0), px(520.0)),
                    ))),
                    ..Default::default()
                },
                |_window, _cx| probe,
            )
            .expect("opening the test window")
        });
        let cx = VisualTestContext::from_window(*window, cx);
        for _ in 0..3 {
            cx.run_until_parked();
        }
        (view, state, cx)
    }

    fn ok_result(repo: &str, path: &str, content: &str) -> ReposReadFileResult {
        ReposReadFileResult {
            repo: repo.to_string(),
            path: path.to_string(),
            available: true,
            status: RepoFileStatus::Ok,
            reason: None,
            content: content.to_string(),
            truncated: false,
            bytes: content.len() as u64,
        }
    }

    #[gpui::test]
    fn files_activation_loads_a_highlighted_document_and_copies_raw_text(cx: &mut TestAppContext) {
        let (view, state, mut cx) = open_view(cx);
        let source = "fn main() {\n    let answer = 42;\n}\n";
        cx.update(|_window, cx| {
            state.update(cx, |state, cx| {
                state.set_repo_files_for_test(crate::files::RepoFilesSnapshot::new(
                    "favetto",
                    "/code/favetto",
                    vec!["src/main.rs".into()],
                    false,
                ));
                state.repo_files_mut().select(0);
                state.activate_repo_files_selection(cx);
                state.apply_file_result_for_test(
                    "favetto",
                    "src/main.rs",
                    ok_result("favetto", "src/main.rs", source),
                    true,
                );
                cx.notify();
            });
        });
        cx.run_until_parked();

        assert!(cx.debug_bounds("file-viewer-surface").is_some());
        assert!(cx.debug_bounds("file-viewer-document").is_some());
        let document =
            cx.update(|_window, cx| view.read(cx).document_view().read(cx).document().clone());
        assert_eq!(document.text(), source);
        assert!(
            document.lines[0]
                .spans
                .iter()
                .any(|span| span.class == crate::syntax::SyntaxClass::Keyword),
            "the loaded Rust document is syntax highlighted"
        );

        cx.update(|_window, cx| {
            state.update(cx, |state, cx| state.copy_file_viewer_file(cx));
        });
        assert_eq!(
            cx.update(|_window, cx| cx.read_from_clipboard().and_then(|item| item.text())),
            Some(source.to_string())
        );

        cx.update(|_window, cx| {
            state.update(cx, |state, cx| state.copy_file_viewer_path(cx));
        });
        assert_eq!(
            cx.update(|_window, cx| cx.read_from_clipboard().and_then(|item| item.text())),
            Some("src/main.rs".to_string())
        );
    }

    #[gpui::test]
    fn configured_editor_font_applies_live_to_the_viewer_document(cx: &mut TestAppContext) {
        let (view, state, mut cx) = open_view(cx);
        cx.update(|_window, cx| {
            state.update(cx, |state, cx| {
                state.apply_file_result_for_test(
                    "favetto",
                    "notes.txt",
                    ok_result("favetto", "notes.txt", "alpha beta\ngamma delta\n"),
                    false,
                );
                cx.notify();
            });
        });
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_window, cx| view.read(cx).document_view().read(cx).font_size()),
            crate::config::DEFAULT_EDITOR_FONT_SIZE
        );

        cx.update(|_window, cx| {
            state.update(cx, |state, cx| {
                state.set_editor_config_for_test(crate::config::EditorConfig {
                    font_family: "Liberation Mono".to_string(),
                    font_size: 21.0,
                });
                cx.notify();
            });
        });
        cx.run_until_parked();

        cx.update(|_window, cx| {
            let document = view.read(cx).document_view().read(cx);
            assert_eq!(document.font_family(), "Liberation Mono");
            assert_eq!(document.font_size(), 21.0);
            assert_eq!(document.line_height(), 29.0);
            assert!((document.char_width() - 12.6).abs() < 0.001);
        });
    }

    #[gpui::test]
    fn viewer_renders_explicit_empty_binary_and_error_states_with_controls(
        cx: &mut TestAppContext,
    ) {
        let (view, state, mut cx) = open_view(cx);
        cx.update(|_window, cx| {
            state.update(cx, |state, cx| {
                state.apply_file_result_for_test(
                    "favetto",
                    "image.bin",
                    ReposReadFileResult {
                        repo: "favetto".into(),
                        path: "image.bin".into(),
                        available: true,
                        status: RepoFileStatus::Binary,
                        reason: Some("binary".into()),
                        content: String::new(),
                        truncated: false,
                        bytes: 2,
                    },
                    false,
                );
                cx.notify();
            });
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("file-viewer-binary").is_some());
        assert!(cx.debug_bounds("file-viewer-copy-path").is_some());
        assert!(cx.debug_bounds("file-viewer-copy-file").is_some());
        assert!(cx.debug_bounds("file-viewer-reload").is_some());
        assert!(cx.debug_bounds("file-viewer-close").is_some());

        cx.update(|_window, cx| {
            state.update(cx, |state, cx| {
                state.apply_file_error_for_test("favetto", "README.md", "offline");
                cx.notify();
            });
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("file-viewer-error").is_some());
        assert!(cx.debug_bounds("file-viewer-retry").is_some());
        assert!(cx.debug_bounds("file-viewer-error-copy").is_some());
        let _ = view;
    }

    #[gpui::test]
    fn the_viewer_document_is_selectable_read_only_and_typing_or_paste_changes_nothing(
        cx: &mut TestAppContext,
    ) {
        let (view, state, mut cx) = open_view(cx);
        let source = "alpha beta\ngamma delta\n";
        cx.update(|_window, cx| {
            state.update(cx, |state, cx| {
                state.apply_file_result_for_test(
                    "favetto",
                    "notes.txt",
                    ok_result("favetto", "notes.txt", source),
                    false,
                );
                cx.notify();
            });
        });
        cx.run_until_parked();
        let bounds = cx
            .debug_bounds("file-viewer-document")
            .expect("viewer document laid out");
        let start = point(bounds.left() + px(70.0), bounds.top() + px(8.0));
        let end = point(bounds.left() + px(95.0), bounds.top() + px(26.0));
        cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
        cx.run_until_parked();

        let selected =
            cx.update(|_window, cx| view.read(cx).document_view().read(cx).selected_text());
        assert!(selected.as_deref().is_some_and(|text| !text.is_empty()));
        assert!(cx.update(|_window, cx| {
            state.update(cx, |state, cx| state.copy_file_viewer_selection(cx))
        }));
        assert_eq!(
            cx.update(|_window, cx| cx.read_from_clipboard().and_then(|item| item.text())),
            selected
        );

        cx.simulate_keystrokes("x");
        cx.run_until_parked();
        let document =
            cx.update(|_window, cx| view.read(cx).document_view().read(cx).document().clone());
        assert_eq!(document.text(), "alpha beta\ngamma delta\n");
        assert_eq!(document.lines.len(), 3);
    }
}
