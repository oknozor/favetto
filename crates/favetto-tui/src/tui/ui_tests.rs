use super::super::app::AgentSelection;
use super::*;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use std::collections::BTreeMap;

use favetto_core::model::{AgentCapabilities, AgentSessionInfo};

fn utc(value: &str) -> Timestamp {
    value.parse().unwrap()
}

fn session(id: &str, agent: &str, headless: bool, running: bool) -> AgentSessionInfo {
    AgentSessionInfo {
        id: id.to_string(),
        agent: agent.to_string(),
        backend: favetto_core::model::AgentBackend::Acp,
        task_id: None,
        running,
        headless,
        session_id: None,
        title: None,
        awaiting_input: None,
        activity: None,
        usage: None,
        load_state: Default::default(),
        load_error: None,
        config_options: Vec::new(),
        modes: None,
        auth: None,
        mcp: None,
    }
}

/// A Ctrl+O picker row built from the live-session fixture above.
fn picker(id: &str, agent: &str, headless: bool, running: bool) -> SessionPickerEntry {
    SessionPickerEntry::from_live(&session(id, agent, headless, running), None)
}

/// Every built-in palette, so render tests exercise all colour paths.
fn all_themes() -> Vec<Theme> {
    vec![
        Theme::opencode_dark(),
        Theme::opencode_light(),
        Theme::catppuccin_dark(),
        Theme::catppuccin_light(),
        Theme::monochrome(),
    ]
}

#[test]
fn tab_regions_cover_every_tab() {
    let regions = tab_layout(&Tab::ALL, 0, 0);
    assert_eq!(regions.len(), Tab::ALL.len());
    for (i, (tab, start, end)) in regions.iter().enumerate() {
        assert_eq!(*tab, Tab::ALL[i]);
        assert!(end > start);
        assert_eq!((end - start) as usize, tab.label().chars().count());
    }
}

#[test]
fn all_tabs_render_without_panic() {
    for theme in all_themes() {
        for tab in Tab::ALL {
            let mut app = App::with_theme(theme);
            app.tab = tab;
            let backend = TestBackend::new(80, 24);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal.draw(|f| draw(f, &mut app)).unwrap();
        }
    }
}

#[test]
fn all_popups_render_without_panic() {
    for theme in all_themes() {
        for popup in [
            Popup::Menu {
                selected: 0,
                filter: TextBuffer::default(),
            },
            Popup::Form(Form {
                kind: super::super::app::FormKind::AddTask,
                title: "Add task to catalog",
                fields: vec!["Task name", "Prompt"],
                current: 0,
                values: Vec::new(),
                input: TextBuffer::default(),
            }),
            Popup::Wizard(Wizard {
                step: WizardStep::Agent,
                selected: 0,
                choices: vec![("opencode".to_string(), "opencode".to_string())],
                providers: Vec::new(),
                capabilities: AgentCapabilities::default(),
                agent_caps: BTreeMap::new(),
                available: BTreeMap::new(),
                agent: None,
                provider: None,
                model: None,
                dir: TextBuffer::default(),
                loading: false,
                error: None,
            }),
            Popup::Wizard(Wizard {
                step: WizardStep::Provider,
                selected: 0,
                choices: Vec::new(),
                providers: Vec::new(),
                capabilities: AgentCapabilities::default(),
                agent_caps: BTreeMap::new(),
                available: BTreeMap::new(),
                agent: Some("opencode".to_string()),
                provider: None,
                model: None,
                dir: TextBuffer::default(),
                loading: true,
                error: Some("boom".to_string()),
            }),
            Popup::TaskVars(TaskVarsForm {
                task: "issue".to_string(),
                vars: vec![crate::tasks::TaskVar {
                    name: "description".to_string(),
                    prompt: "Describe".to_string(),
                    default: Some("draft".to_string()),
                    required: true,
                    multiline: false,
                    var_type: crate::tasks::VarType::String,
                    choices: None,
                }],
                current: 0,
                values: vec![TextBuffer::new("draft")],
                choice_selected: vec![0],
                show_overrides: false,
                agent: TextBuffer::default(),
                provider: TextBuffer::default(),
                model: TextBuffer::default(),
                error: None,
            }),
            Popup::Help { scroll: 0 },
            Popup::Workflow {
                scroll: 0,
                hscroll: 0,
            },
            runtime_popup(uuid::Uuid::new_v4(), None),
            Popup::Sessions {
                selected: 0,
                sessions: vec![
                    picker("s1", "opencode", false, true),
                    picker("s2", "pi", true, false),
                ],
                filter: TextBuffer::default(),
            },
            Popup::SessionOptions(
                SessionOptionsPopup::new(
                    &[favetto_core::model::SessionConfigOption {
                        id: "model".to_string(),
                        name: "Model".to_string(),
                        description: None,
                        category: Some("model".to_string()),
                        kind: favetto_core::model::SessionConfigKind::Select {
                            current_value: "a".to_string(),
                            choices: favetto_core::model::SessionConfigChoices::Ungrouped {
                                options: vec![favetto_core::model::SessionConfigChoice {
                                    value: "a".to_string(),
                                    name: "A".to_string(),
                                    description: None,
                                }],
                            },
                        },
                    }],
                    Some(&favetto_core::model::SessionModes {
                        current_mode_id: "build".to_string(),
                        available_modes: vec![favetto_core::model::SessionMode {
                            id: "build".to_string(),
                            name: "Build".to_string(),
                            description: None,
                        }],
                    }),
                )
                .expect("session options rows"),
            ),
            Popup::Reply(ReplyPrompt::new(
                "s1".to_string(),
                favetto_core::model::InputRequest {
                    id: "perm_1".to_string(),
                    kind: favetto_core::model::AwaitingInputKind::Permission,
                    message: "Allow bash?".to_string(),
                    options: vec!["Allow once".to_string(), "Reject".to_string()],
                    allow_always: true,
                    form: None,
                },
            )),
            Popup::Confirm(ConfirmPrompt {
                title: " Cancel task ",
                message: vec!["Cancel task 'stuck' (attempt 2)?".to_string()],
                method: favetto_core::rpc::method::TASKS_CANCEL,
                params: serde_json::json!({ "id": uuid::Uuid::nil() }),
            }),
            // Renders the "no longer in the list" fallback for an unknown id.
            Popup::TaskError {
                task_id: uuid::Uuid::new_v4(),
            },
            Popup::TaskResult {
                task: Box::new(geom_task("new_issues")),
            },
            Popup::RepoPicker {
                selected: 0,
                filter: TextBuffer::new("fav"),
            },
            Popup::TaskPicker {
                selected: 0,
                filter: TextBuffer::new("tri"),
            },
            Popup::ThemePicker {
                selected: 0,
                entries: vec![
                    ThemeChoice::Header("Theme"),
                    ThemeChoice::Choice {
                        theme: "opencode".to_string(),
                        mode: super::super::theme::ThemeMode::Dark,
                        label: "Opencode".to_string(),
                    },
                    ThemeChoice::Header("Mode"),
                    ThemeChoice::Choice {
                        theme: "opencode".to_string(),
                        mode: super::super::theme::ThemeMode::Light,
                        label: "Light".to_string(),
                    },
                ],
                original: Theme::dark(),
            },
            Popup::ConfigError {
                path: "/home/u/.config/favetto/config.toml".to_string(),
                errors: vec![
                    "invalid type: string, expected a boolean for key `executor.parallel`"
                        .to_string(),
                ],
            },
        ] {
            let mut app = App::with_theme(theme);
            app.popup = popup;
            let backend = TestBackend::new(100, 40);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal.draw(|f| draw(f, &mut app)).unwrap();
        }
    }
}

#[test]
fn command_palette_renders_title_search_and_groups() {
    let mut app = App::new();
    app.open_menu();
    // A wider frame so the halved palette still fits every label + shortcut.
    let text = render_text(&mut app, 140, 40);
    assert!(text.contains("Commands"), "title missing: {text:?}");
    assert!(text.contains("esc"), "esc hint missing: {text:?}");
    assert!(text.contains("search:"), "search row missing: {text:?}");
    for header in ["Tasks", "Catalog", "Repositories", "Appearance", "Help"] {
        assert!(text.contains(header), "section {header} missing: {text:?}");
    }
    assert!(text.contains("Open docs"), "docs command missing: {text:?}");
    // Every command carries its right-aligned Ctrl+X shortcut.
    for shortcut in [
        "Ctrl+X n", "Ctrl+X l", "Ctrl+X a", "Ctrl+X s", "Ctrl+X r", "Ctrl+X R", "Ctrl+X t",
        "Ctrl+X h",
    ] {
        assert!(
            text.contains(shortcut),
            "shortcut {shortcut} missing: {text:?}"
        );
    }
    // The old bordered `Ctrl+P — Actions` title is gone.
    assert!(
        !text.contains("Ctrl+P — Actions"),
        "old title still rendered: {text:?}"
    );
}

#[test]
fn task_picker_renders_grouped_tasks_and_search() {
    let mut repo_entry = catalog_entry("repo:favetto/triage");
    repo_entry.repo = Some("favetto".to_string());
    let mut app = App::new();
    app.set_catalog(vec![catalog_entry("plan"), repo_entry]);
    app.open_task_picker();

    let text = render_text(&mut app, 100, 40);
    assert!(text.contains("Launch task"), "title missing: {text:?}");
    assert!(text.contains("esc"), "esc hint missing: {text:?}");
    assert!(text.contains("search:"), "search row missing: {text:?}");
    assert!(text.contains("Global"), "global header missing: {text:?}");
    assert!(text.contains("favetto"), "repo header missing: {text:?}");
    assert!(text.contains("plan"), "global task missing: {text:?}");
    assert!(text.contains("triage"), "repo task missing: {text:?}");
}

#[test]
fn command_palette_is_left_aligned_with_section_gaps() {
    let mut app = App::new();
    app.open_menu();
    let lines = render_lines(&mut app, 100, 40);

    // Anchor on the search row: the title sits above it, then a blank gap row,
    // then the first section header and its first command.
    let search_idx = lines
        .iter()
        .position(|l| l.contains("search:"))
        .unwrap_or_else(|| panic!("search row: {lines:#?}"));
    let title = &lines[search_idx - 1];
    let header = &lines[search_idx + 2];
    let command = &lines[search_idx + 3];

    // The title, the section header, and the command all share one left column.
    let title_col = title.find("Commands").unwrap();
    let header_col = header.find("Tasks").unwrap();
    let command_col = command.find("New one-shot task").unwrap();
    assert_eq!(
        title_col, header_col,
        "header not aligned to title: {lines:#?}"
    );
    assert_eq!(
        header_col, command_col,
        "command not aligned to header: {lines:#?}"
    );

    // Exactly one blank row separates the Tasks and Catalog sections.
    let new_idx = search_idx + 3;
    let launch_idx = search_idx + 4;
    let catalog_idx = search_idx + 6;
    assert!(
        lines[new_idx].contains("New one-shot task")
            && lines[launch_idx].contains("Launch task")
            && lines[catalog_idx].contains("Catalog"),
        "unexpected section layout: {lines:#?}"
    );
    assert!(
        lines[launch_idx + 1].chars().all(|c| c == '│' || c == ' '),
        "expected a blank row between sections: {lines:#?}"
    );
    // And no blank row between a header and its first command.
    assert!(
        lines[catalog_idx + 1].contains("Add task to catalog"),
        "no blank row must separate a header from its entries: {lines:#?}"
    );
}

#[test]
fn command_palette_search_hides_non_matching_commands() {
    let mut app = App::new();
    app.open_menu();
    for c in "docs".chars() {
        app.handle_key(ratatui::crossterm::event::KeyEvent::new(
            ratatui::crossterm::event::KeyCode::Char(c),
            ratatui::crossterm::event::KeyModifiers::empty(),
        ));
    }
    let text = render_text(&mut app, 100, 40);
    assert!(text.contains("Open docs"), "match missing: {text:?}");
    assert!(
        !text.contains("New one-shot task"),
        "non-matching command still rendered: {text:?}"
    );
}

#[test]
fn command_palette_uses_the_surface_background() {
    for theme in all_themes() {
        let mut app = App::with_theme(theme);
        app.open_menu();
        let backend = TestBackend::new(100, 40);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| draw(f, &mut app)).unwrap();
        let buffer = terminal.backend().buffer();
        // A cell inside the centred panel is painted with the raised base rung.
        assert_eq!(
            buffer.cell((50, 20)).unwrap().bg,
            theme.raised(RaisedLevel::Base)
        );
    }
}

#[test]
fn leader_mode_paints_the_scrim() {
    let theme = Theme::dark();
    let mut app = App::with_theme(theme);
    app.leader_until = Some(std::time::Instant::now() + std::time::Duration::from_secs(5));
    let backend = TestBackend::new(100, 40);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| draw(f, &mut app)).unwrap();

    // The active view is dimmed behind the which-key hint.
    let scrim = theme.scrim().bg.expect("scrim has a background");
    assert_eq!(terminal.backend().buffer().cell((0, 0)).unwrap().bg, scrim);
}

#[test]
fn leader_mode_lists_shortcuts() {
    let mut app = App::new();
    app.leader_until = Some(std::time::Instant::now() + std::time::Duration::from_secs(5));
    let text = render_text(&mut app, 100, 40);
    assert!(text.contains("Shortcuts"), "leader title missing: {text:?}");
    assert!(text.contains("Ctrl+X"), "leader hint missing: {text:?}");
    assert!(
        text.contains("Open docs"),
        "leader command missing: {text:?}"
    );
    assert!(
        text.contains("New one-shot task"),
        "leader command missing: {text:?}"
    );
}

#[test]
fn leader_mode_renders_on_small_terminal() {
    let mut app = App::new();
    app.leader_until = Some(std::time::Instant::now() + std::time::Duration::from_secs(5));
    // Must not panic when the hint is larger than the terminal.
    let _ = render_text(&mut app, 20, 6);
}

#[test]
fn wizard_marks_unavailable_agent() {
    let mut app = App::new();
    app.popup = Popup::Wizard(Wizard {
        step: WizardStep::Agent,
        selected: 0,
        choices: vec![
            ("opencode".to_string(), "opencode".to_string()),
            ("claude".to_string(), "claude".to_string()),
        ],
        providers: Vec::new(),
        capabilities: AgentCapabilities::default(),
        agent_caps: BTreeMap::new(),
        available: BTreeMap::from([
            ("opencode".to_string(), true),
            ("claude".to_string(), false),
        ]),
        agent: None,
        provider: None,
        model: None,
        dir: TextBuffer::default(),
        loading: false,
        error: None,
    });

    let text = render_text(&mut app, 100, 40);
    assert!(
        text.contains("claude (not installed)"),
        "unavailable marker missing: {text:?}"
    );
}

#[test]
fn base_surface_paints_theme_background() {
    let theme = Theme::dark();
    let mut app = App::with_theme(theme);
    app.tab = Tab::Notifications;
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| draw(f, &mut app)).unwrap();

    let buffer = terminal.backend().buffer();
    // A cell inside an otherwise-empty notifications table row.
    let cell = buffer.cell((3, 2)).unwrap();
    assert_eq!(cell.bg, theme.bg());
    // Guard against a regression to `Color::Reset` on the base paint.
    assert_ne!(theme.bg(), Color::Reset);
}

#[test]
fn dialog_scrim_covers_the_frame() {
    let theme = Theme::dark();
    let mut app = App::with_theme(theme);
    app.popup = Popup::Help { scroll: 0 };
    let backend = TestBackend::new(100, 40);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| draw(f, &mut app)).unwrap();

    // A corner cell lies outside the centred dialog: the scrim covers it.
    let scrim = theme.scrim().bg.expect("scrim has a background");
    assert_eq!(terminal.backend().buffer().cell((0, 0)).unwrap().bg, scrim);
    assert_ne!(scrim, theme.bg());
}

#[test]
fn active_tab_uses_raised_surface_and_focus_underline() {
    let theme = Theme::dark();
    let mut app = App::with_theme(theme);
    app.tab = Tab::Tasks;
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| draw(f, &mut app)).unwrap();

    let regions = tab_layout(&Tab::ALL, 0, 0);
    let (_, start, end) = regions[0];
    let buffer = terminal.backend().buffer();
    assert_eq!(
        buffer.cell((start, 0)).unwrap().bg,
        theme.background.raised.high
    );
    // The active tab's underline spans its columns on the second chrome row.
    assert_eq!(
        buffer.cell((start, 1)).unwrap().bg,
        theme.border.active,
        "underline missing at {start}"
    );
    // An inactive tab stays on the base surface.
    let (_, next_start, _) = regions[1];
    assert_eq!(buffer.cell((next_start, 0)).unwrap().bg, theme.bg());
    let _ = end;
}

#[test]
fn status_bar_degrades_at_eighty_columns() {
    let mut app = App::new();
    // The contextual hint is the lowest-priority right-hand segment.
    let wide = render_text(&mut app, 200, 24);
    assert!(
        wide.contains("cancel root"),
        "hint missing when wide: {wide:?}"
    );
    let narrow = render_text(&mut app, 80, 24);
    assert!(
        !narrow.contains("cancel root"),
        "hint should be dropped at 80 columns: {narrow:?}"
    );
    assert!(narrow.contains("connected") || narrow.contains("connecting"));
}

#[test]
fn theme_picker_renders_bundled_themes_and_modes() {
    let mut app = App::with_theme(Theme::dark());
    app.open_theme_picker();
    let text = render_text(&mut app, 100, 40);
    assert!(text.contains("Opencode"), "theme missing: {text:?}");
    assert!(text.contains("Mode"), "mode header missing: {text:?}");
    assert!(text.contains("System"), "mode choice missing: {text:?}");
}

#[test]
fn status_bar_shows_connection_dot() {
    let mut app = App::new();
    app.conn = ConnState::Connected;
    let text = render_text(&mut app, 100, 24);
    assert!(text.contains('●'), "connected dot missing: {text:?}");

    app.conn = ConnState::Disconnected;
    let text = render_text(&mut app, 100, 24);
    assert!(text.contains('○'), "disconnected dot missing: {text:?}");
}

#[test]
fn running_task_renders_throbber_and_selection_uses_theme() {
    let theme = Theme::dark();
    let mut app = App::with_theme(theme);
    app.tab = Tab::Tasks;
    let mut running = geom_task("r");
    running.status = favetto_core::model::TaskStatus::Running;
    app.tasks = vec![running];

    let text = render_text(&mut app, 100, 24);
    // The `BRAILLE_SIX` throbber set used by `throbber_span`.
    const BRAILLE: [char; 6] = ['⠷', '⠯', '⠟', '⠻', '⠽', '⠾'];
    assert!(
        BRAILLE.iter().any(|c| text.contains(*c)),
        "throbber glyph missing: {text:?}"
    );

    // The throbber span actually changes across animation steps.
    let mut state = throbber_widgets_tui::ThrobberState::default();
    let first = throbber_span(theme, &state).content.to_string();
    state.calc_next();
    let second = throbber_span(theme, &state).content.to_string();
    assert_ne!(first, second);
}

#[test]
fn status_line_shows_awaiting_input() {
    let theme = Theme::dark();
    let state = throbber_widgets_tui::ThrobberState::default();
    let line = status_line(TaskStatus::AwaitingInput, 0, theme, &state);
    let text: String = line.spans.iter().map(|s| s.content.to_string()).collect();
    assert!(text.contains('!'), "glyph missing: {text:?}");
    assert!(text.contains("awaiting"), "label missing: {text:?}");
}

#[test]
fn status_line_folds_in_attempt_when_retried() {
    let theme = Theme::dark();
    let state = throbber_widgets_tui::ThrobberState::default();

    // A task that has never been claimed has no attempt suffix.
    let fresh = status_line(TaskStatus::Pending, 0, theme, &state);
    let fresh: String = fresh.spans.iter().map(|s| s.content.to_string()).collect();
    assert!(!fresh.contains('#'), "unexpected attempt: {fresh:?}");

    // A retried task shows which attempt it is on.
    let retried = status_line(TaskStatus::Failed, 2, theme, &state);
    let retried: String = retried
        .spans
        .iter()
        .map(|s| s.content.to_string())
        .collect();
    assert!(retried.contains("#2"), "attempt missing: {retried:?}");
}

/// A succeeded parent and a failed child whose repo differs only by case. The
/// Tasks banner and the status bar must name the full target and the reason.
fn spawn_failure_app() -> App {
    use favetto_core::model::Failure;

    let mut app = App::new();
    let mut parent = geom_task("repo:favetto/triage_issues");
    parent.status = TaskStatus::Succeeded;
    parent.finished_at = Some(Timestamp::now() - time::Duration::seconds(10));

    let mut child = geom_task("repo:Favetto/plan_issue");
    child.status = TaskStatus::Failed;
    child.parent_id = Some(parent.id);
    child.root_id = Some(parent.id);
    child.error = Some("task 'repo:Favetto/plan_issue' not found in the catalog".to_string());
    child.failure = Some(Failure::new(
        FailureKind::InvalidInput,
        "task 'repo:Favetto/plan_issue' not found in the catalog",
    ));
    child.finished_at = Some(Timestamp::now());

    app.tasks = vec![parent, child];
    app
}

#[test]
fn tasks_surface_shows_a_persistent_spawn_failure_banner() {
    let mut app = spawn_failure_app();
    app.tab = Tab::Tasks;
    let text = render_text(&mut app, 200, 30);
    assert!(text.contains("SPAWN FAILED"), "banner missing: {text:?}");
    assert!(
        text.contains("repo:Favetto/plan_issue"),
        "full target missing: {text:?}"
    );
    assert!(
        text.contains("not found in the catalog"),
        "reason missing: {text:?}"
    );
    assert!(
        text.contains("which succeeded"),
        "parent context missing: {text:?}"
    );
    assert!(
        text.contains("[d] dismiss"),
        "dismiss hint missing: {text:?}"
    );
}

#[test]
fn dismissing_the_spawn_failure_banner_clears_it_and_the_status_notice() {
    let mut app = spawn_failure_app();
    app.tab = Tab::Tasks;
    app.dismiss_launch_failures();
    let text = render_text(&mut app, 240, 30);
    assert!(
        !text.contains("SPAWN FAILED"),
        "banner still shown: {text:?}"
    );
    assert!(
        !text.contains("spawn launch failed"),
        "status notice still shown: {text:?}"
    );

    // The run's popup keeps naming the failure after dismissal.
    let child = app
        .tasks
        .iter()
        .find(|task| task.status == TaskStatus::Failed)
        .expect("failed child")
        .clone();
    app.popup = Popup::TaskResult {
        task: Box::new(child),
    };
    let text = render_text(&mut app, 200, 40);
    assert!(text.contains("Launch failure"), "{text:?}");
    assert!(text.contains("repo:Favetto/plan_issue"), "{text:?}");
}

#[test]
fn status_bar_surfaces_failed_spawn_launches() {
    let mut app = spawn_failure_app();
    app.tab = Tab::Events;
    let text = render_text(&mut app, 240, 30);
    assert!(
        text.contains("spawn launch failed"),
        "status warning missing: {text:?}"
    );
    assert!(
        text.contains("repo:Favetto/plan_issue"),
        "target missing from the status bar: {text:?}"
    );
}

#[test]
fn healthy_workflows_do_not_show_a_launch_failure_warning() {
    let mut app = App::new();
    let mut parent = geom_task("repo:favetto/triage_issues");
    parent.status = TaskStatus::Succeeded;
    parent.finished_at = Some(Timestamp::now() - time::Duration::seconds(10));
    let mut child = geom_task("repo:favetto/plan_issue");
    child.status = TaskStatus::Succeeded;
    child.parent_id = Some(parent.id);
    child.root_id = Some(parent.id);
    app.tasks = vec![parent, child];

    let text = render_text(&mut app, 200, 30);
    assert!(!text.contains("SPAWN FAILED"), "{text:?}");
    assert!(!text.contains("spawn launch failed"), "{text:?}");
}

#[test]
fn result_popup_names_the_full_launch_target_and_reason() {
    let mut app = spawn_failure_app();
    let child = app
        .tasks
        .iter()
        .find(|task| task.status == TaskStatus::Failed)
        .expect("failed child")
        .clone();
    app.popup = Popup::TaskResult {
        task: Box::new(child),
    };
    let text = render_text(&mut app, 200, 40);
    assert!(text.contains("Launch failure"), "{text:?}");
    assert!(text.contains("repo:Favetto/plan_issue"), "{text:?}");
    assert!(text.contains("not found in the catalog"), "{text:?}");
    assert!(text.contains("which succeeded"), "{text:?}");
}

#[test]
fn workflow_runtime_warns_about_a_succeeded_parent_with_a_failed_spawn() {
    use favetto_core::workflow::{WorkflowInspect, WorkflowState, WorkflowTaskView};

    let mut app = spawn_failure_app();
    let parent = app.tasks[0].clone();
    let child = app.tasks[1].clone();
    let root = parent.id;
    app.popup = runtime_popup(
        root,
        Some(WorkflowInspect {
            root_id: root,
            root_task: parent.name.clone(),
            state: WorkflowState::Succeeded,
            tasks: vec![
                WorkflowTaskView {
                    id: parent.id,
                    name: parent.name.clone(),
                    status: TaskStatus::Succeeded,
                    attempt: 1,
                    summary: None,
                },
                WorkflowTaskView {
                    id: child.id,
                    name: child.name.clone(),
                    status: TaskStatus::Failed,
                    attempt: 1,
                    summary: child.error.clone(),
                },
            ],
            ready: Vec::new(),
            running: Vec::new(),
            failed: vec![child.id],
            blocked: Vec::new(),
        }),
    );
    let text = render_text(&mut app, 200, 40);
    assert!(text.contains("Launch failed"), "{text:?}");
    assert!(text.contains("repo:Favetto/plan_issue"), "{text:?}");
    assert!(text.contains("not found in the catalog"), "{text:?}");
    assert!(text.contains("which succeeded"), "{text:?}");
}

#[test]
fn failed_task_renders_typed_failure_and_retryability() {
    use favetto_core::model::Failure;

    let mut app = App::new();
    app.tab = Tab::Tasks;
    let mut task = geom_task("flaky");
    task.status = TaskStatus::Failed;
    task.attempt = 2;
    task.failure = Some(Failure {
        kind: FailureKind::Infrastructure,
        message: "PTY died".to_string(),
        retryable: true,
    });
    let task_id = task.id;
    app.tasks = vec![task];
    app.popup = Popup::TaskError { task_id };

    let text = render_text(&mut app, 200, 24);
    assert!(text.contains("infrastructure"), "kind missing: {text:?}");
    assert!(text.contains("PTY died"), "message missing: {text:?}");
    assert!(text.contains("retryable"), "retryability missing: {text:?}");
    assert!(
        !text.contains("not retryable"),
        "unexpected non-retryable hint: {text:?}"
    );
}

#[test]
fn failed_task_renders_non_retryable_hint() {
    use favetto_core::model::Failure;

    let mut app = App::new();
    app.tab = Tab::Tasks;
    let mut task = geom_task("rejected");
    task.status = TaskStatus::Failed;
    task.failure = Some(Failure {
        kind: FailureKind::Agent,
        message: "exit 1".to_string(),
        retryable: false,
    });
    let task_id = task.id;
    app.tasks = vec![task];
    app.popup = Popup::TaskError { task_id };

    let text = render_text(&mut app, 200, 24);
    assert!(text.contains("agent"), "kind missing: {text:?}");
    assert!(text.contains("exit 1"), "message missing: {text:?}");
    assert!(text.contains("not retryable"), "hint missing: {text:?}");
}

#[test]
fn failed_task_without_typed_failure_falls_back_to_error() {
    let mut app = App::new();
    app.tab = Tab::Tasks;
    let mut task = geom_task("legacy");
    task.status = TaskStatus::Failed;
    task.error = Some("boom".to_string());
    let task_id = task.id;
    app.tasks = vec![task];
    app.popup = Popup::TaskError { task_id };

    let text = render_text(&mut app, 200, 24);
    assert!(text.contains("boom"), "error missing: {text:?}");
}

#[test]
fn task_error_popup_strips_repo_prefix_from_header() {
    let mut app = App::new();
    app.tab = Tab::Tasks;
    let task = geom_task("repo:my-repo/triage");
    let task_id = task.id;
    app.tasks = vec![task];
    app.popup = Popup::TaskError { task_id };

    let text = render_text(&mut app, 200, 24);
    assert!(text.contains("triage"), "bare name missing: {text:?}");
    assert!(
        !text.contains("repo:my-repo/triage"),
        "storage identity must not leak: {text:?}"
    );
}

#[test]
fn task_error_popup_shows_missing_hint() {
    let mut app = App::new();
    app.tab = Tab::Tasks;
    let task = geom_task("clean");
    let task_id = task.id;
    app.tasks = vec![task];
    app.popup = Popup::TaskError { task_id };

    let text = render_text(&mut app, 200, 24);
    assert!(
        text.contains("(no error recorded)"),
        "empty-state hint missing: {text:?}"
    );
}

#[test]
fn task_result_popup_renders_summary_and_status() {
    let mut app = App::new();
    app.tab = Tab::Tasks;
    let mut task = geom_task("repo:my-repo/new_issues");
    task.status = TaskStatus::Succeeded;
    task.output = Some(serde_json::json!({
        "agent": null,
        "envelope": { "summary": "http 200: created 2 issues", "outputs": {} }
    }));
    app.open_task_result(task);

    let text = render_text(&mut app, 200, 24);
    assert!(text.contains("Action result"), "title missing: {text:?}");
    assert!(text.contains("status:"), "status label missing: {text:?}");
    assert!(text.contains("succeeded"), "status missing: {text:?}");
    assert!(
        text.contains("http 200: created 2 issues"),
        "summary missing: {text:?}"
    );
    assert!(
        text.contains("new_issues") && text.contains("repo:my-repo/new_issues"),
        "the full target must stay visible: {text:?}"
    );
}

#[test]
fn task_result_popup_shows_missing_summary_hint() {
    let mut app = App::new();
    app.tab = Tab::Tasks;
    app.open_task_result(geom_task("empty"));

    let text = render_text(&mut app, 200, 24);
    assert!(
        text.contains("(no summary recorded)"),
        "empty-state hint missing: {text:?}"
    );
}

#[test]
fn tasks_table_omits_the_error_column() {
    let mut app = App::new();
    app.tab = Tab::Tasks;
    let mut task = geom_task("legacy");
    task.status = TaskStatus::Failed;
    task.error = Some("inline-boom".to_string());
    app.tasks = vec![task];

    let text = render_text(&mut app, 200, 24);
    assert!(text.contains("TOKEN"), "token header missing: {text:?}");
    assert!(text.contains("COST"), "cost header missing: {text:?}");
    assert!(
        !text.contains("inline-boom"),
        "error text must not render inline: {text:?}"
    );
}

#[test]
fn status_bar_counts_awaiting_input_tasks() {
    let mut app = App::new();
    app.tab = Tab::Tasks;
    let mut blocked = geom_task("blocked");
    blocked.status = TaskStatus::AwaitingInput;
    app.tasks = vec![blocked];

    let text = render_text(&mut app, 120, 24);
    assert!(
        text.contains("awaiting input"),
        "status bar missing: {text:?}"
    );
    assert!(text.contains("open agent"), "hint missing: {text:?}");
}

#[test]
fn task_session_title_renders_in_session_column() {
    let mut app = App::new();
    app.tab = Tab::Tasks;
    let mut task = geom_task("implement_favetto_issue");
    task.session_title = Some("Implement issue 31 title column".to_string());
    app.tasks = vec![task];

    // Wide enough that every fixed column fits and SESSION is not compressed.
    let text = render_text(&mut app, 200, 24);
    assert!(text.contains("SESSION"), "header missing: {text:?}");
    assert!(
        text.contains("Implement issue 31"),
        "title missing: {text:?}"
    );
}

#[test]
fn task_without_session_title_renders_blank_cell() {
    let mut app = App::new();
    app.tab = Tab::Tasks;
    app.tasks = vec![geom_task("no_title")];

    // No panic and no stray title text. Wide enough that every fixed column
    // (now including KIND) fits and SESSION is not compressed.
    let text = render_text(&mut app, 200, 24);
    assert!(text.contains("SESSION"), "header missing: {text:?}");
}

#[test]
fn started_formats_absolute_time_and_placeholder() {
    assert_eq!(started(None), "—");
    let t = utc("2026-10-14T09:15:00Z");
    assert_eq!(started(Some(t)), "2026-10-14 09:15");
}

#[test]
fn duration_uses_finished_then_live_elapsed_and_placeholder() {
    let t0 = utc("2026-10-14T09:15:00Z");
    let now = utc("2026-10-14T09:15:45Z");

    // Never started: both states render the placeholder.
    assert_eq!(duration(None, None, now), "—");

    // Finished runs use `finished - started`.
    assert_eq!(
        duration(Some(t0), Some(t0 + time::Duration::seconds(12)), now),
        "12s"
    );
    assert_eq!(
        duration(Some(t0), Some(t0 + time::Duration::minutes(3)), now),
        "3m"
    );
    assert_eq!(
        duration(Some(t0), Some(t0 + time::Duration::minutes(80)), now),
        "1h20m"
    );
    assert_eq!(
        duration(Some(t0), Some(t0 + time::Duration::hours(51)), now),
        "2d3h"
    );

    // Live runs (no `finished_at`) fall back to `now - started`.
    assert_eq!(duration(Some(t0), None, now), "45s");
}

#[test]
fn compact_duration_buckets_by_magnitude() {
    assert_eq!(compact_duration(0), "0s");
    assert_eq!(compact_duration(59), "59s");
    assert_eq!(compact_duration(60), "1m");
    assert_eq!(compact_duration(3_599), "59m");
    assert_eq!(compact_duration(3_600), "1h");
    assert_eq!(compact_duration(4_800), "1h20m");
    assert_eq!(compact_duration(86_400), "1d");
    assert_eq!(compact_duration(183_600), "2d3h");
}

#[test]
fn tasks_table_shows_started_and_duration_headers() {
    let mut app = App::new();
    app.tab = Tab::Tasks;
    app.tasks = vec![geom_task("history")];

    let text = render_text(&mut app, 200, 24);
    assert!(text.contains("STARTED"), "started header missing: {text:?}");
    assert!(
        text.contains("DURATION"),
        "duration header missing: {text:?}"
    );
    assert!(!text.contains("AGE"), "stale age header: {text:?}");
}

#[test]
fn tasks_table_pending_row_shows_placeholders() {
    let mut app = App::new();
    app.tab = Tab::Tasks;
    // `geom_task` leaves started_at/finished_at as None.
    app.tasks = vec![geom_task("pending")];

    let text = render_text(&mut app, 200, 24);
    // Activity/token/cost plus the two new cells all fall back to the placeholder.
    assert!(
        text.matches('—').count() >= 5,
        "placeholder cells missing: {text:?}"
    );
}

#[test]
fn tasks_table_running_and_finished_rows_show_lifecycle() {
    use time::Duration;

    let mut app = App::new();
    app.tab = Tab::Tasks;

    let start = Timestamp::now() - Duration::minutes(2);
    let mut running = geom_task("running");
    running.status = TaskStatus::Running;
    running.started_at = Some(start);
    // finished_at stays None: the cell shows the live elapsed time.

    let mut finished = geom_task("finished");
    finished.status = TaskStatus::Succeeded;
    finished.started_at = Some(start);
    finished.finished_at = Some(start + Duration::seconds(12));

    app.tasks = vec![running, finished];
    let text = render_text(&mut app, 200, 24);
    assert!(text.contains("2m"), "live duration missing: {text:?}");
    assert!(text.contains("12s"), "finished duration missing: {text:?}");
}

#[test]
fn truncate_ellipsis_shortens_with_marker() {
    assert_eq!(truncate_ellipsis("short", 28), "short");
    let long = "a".repeat(40);
    let truncated = truncate_ellipsis(&long, 28);
    assert_eq!(truncated.chars().count(), 28);
    assert!(truncated.ends_with('…'));
}

#[test]
fn agent_default_colors_adopt_theme() {
    let theme = Theme::dark();
    let mut parser = vt100::Parser::new(4, 20, 0);
    parser.process(b"plain");
    let cell = parser.screen().cell(0, 0).unwrap();
    let style = cell_style(cell, theme);
    assert_eq!(style.fg, Some(theme.fg()));
    assert_eq!(style.bg, Some(theme.bg()));

    // Explicit colours are preserved, not replaced by the theme default.
    let mut parser = vt100::Parser::new(4, 20, 0);
    parser.process(b"\x1b[31mX");
    let cell = parser.screen().cell(0, 0).unwrap();
    let style = cell_style(cell, theme);
    assert_eq!(style.fg, Some(Color::Indexed(1)));
}

fn render_text(app: &mut App, width: u16, height: u16) -> String {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| draw(f, app)).unwrap();
    let buffer = terminal.backend().buffer();
    let area = *buffer.area();
    let mut text = String::new();
    for y in 0..area.height {
        for x in 0..area.width {
            if let Some(cell) = buffer.cell((x, y)) {
                text.push_str(cell.symbol());
            }
        }
    }
    text
}

/// Render and return one trailing-trimmed string per screen row, so tests can
/// reason about layout (alignment, blank separators) rather than a flat dump.
fn render_lines(app: &mut App, width: u16, height: u16) -> Vec<String> {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| draw(f, app)).unwrap();
    let buffer = terminal.backend().buffer();
    let area = *buffer.area();
    (0..area.height)
        .map(|y| {
            let mut line: String = (0..area.width)
                .filter_map(|x| buffer.cell((x, y)).map(|c| c.symbol()))
                .collect();
            let trimmed = line.trim_end().len();
            line.truncate(trimmed);
            line
        })
        .collect()
}

#[test]
fn help_overlay_renders_shortcuts() {
    let mut app = App::new();
    app.popup = Popup::Help { scroll: 0 };
    let text = render_text(&mut app, 100, 40);
    assert!(text.contains("Help"), "help title missing: {text:?}");
    assert!(text.contains("Global"), "global section missing: {text:?}");
    assert!(text.contains("Ctrl+P"), "Ctrl+P row missing: {text:?}");
}

#[test]
fn help_overlay_lists_sound_mute() {
    let mut app = App::new();
    app.popup = Popup::Help { scroll: 0 };
    let text = render_text(&mut app, 100, 40);
    assert!(
        text.contains("mute/unmute sound"),
        "sound help row missing: {text:?}"
    );
}

#[test]
fn help_overlay_lists_workflow_key() {
    let mut app = App::new();
    app.popup = Popup::Help { scroll: 0 };
    let text = render_text(&mut app, 100, 40);
    assert!(
        text.contains("workflow graph"),
        "workflow help row missing: {text:?}"
    );
}

#[test]
fn help_overlay_lists_editor_key() {
    let mut app = App::new();
    app.popup = Popup::Help { scroll: 0 };
    let text = render_text(&mut app, 100, 45);
    assert!(
        text.contains("edit the selected task"),
        "editor help row missing: {text:?}"
    );
}

#[test]
fn help_overlay_lists_leader_shortcuts() {
    let mut app = App::new();
    app.popup = Popup::Help { scroll: 0 };
    let text = render_text(&mut app, 120, 60);
    assert!(
        text.contains("shortcut leader"),
        "leader help row missing: {text:?}"
    );
    for key in ["Ctrl+X n", "Ctrl+X h", "Ctrl+X R"] {
        assert!(
            help_section_has_key("Global", key),
            "Global section must document {key}"
        );
    }
}

/// Look up a `?` overlay section by its title. Panics if the section is missing,
/// which is itself a regression: the tests below pin the sections that must exist.
fn help_section(name: &str) -> &'static [(&'static str, &'static str)] {
    HELP_SECTIONS
        .iter()
        .find(|(section, _)| *section == name)
        .map(|(_, rows)| *rows)
        .unwrap_or_else(|| panic!("help section not found: {name}"))
}

fn help_section_has_key(name: &str, key: &str) -> bool {
    help_section(name).iter().any(|(k, _)| *k == key)
}

#[test]
fn help_page_keys_scoped_to_events_and_catalog() {
    // ↑/↓ select on every list, but page keys only move/scroll the lists that
    // actually handle them (Events and Catalog's preview pane).
    let lists = help_section("Lists (Tasks, Catalog, Events, Scheduler, Notifications)");
    assert!(lists.iter().any(|(k, _)| *k == "↑ / ↓"));
    assert!(
        lists.iter().all(|(k, _)| !k.contains("PageUp")),
        "page keys must not be advertised for every list: {lists:?}"
    );
    assert!(help_section_has_key("Events tab", "PageUp / PageDown"));
    assert!(help_section_has_key(
        "Catalog tab",
        "PageUp / PageDown / wheel"
    ));
}

#[test]
fn help_multiline_and_submit_keys_scoped_to_task_input() {
    // The generic form treats every Enter as next/submit and the wizard uses ↑/↓
    // for selection, so these rows only hold for the task-input form.
    let text_fields = help_section("Text fields (task input / forms / wizard)");
    for key in ["↑ / ↓", "Shift+Enter / Alt+Enter", "Ctrl+Enter"] {
        assert!(
            !text_fields.iter().any(|(k, _)| *k == key),
            "generic text fields must not claim {key}: {text_fields:?}"
        );
    }

    let task_input = help_section("Task input (multiline vars)");
    for key in ["↑ / ↓", "Shift+Enter / Alt+Enter", "Ctrl+Enter"] {
        assert!(
            task_input.iter().any(|(k, _)| *k == key),
            "task input must document {key}: {task_input:?}"
        );
    }
}

#[test]
fn help_overlay_lists_cancel_and_retry() {
    let mut app = App::new();
    app.popup = Popup::Help { scroll: 0 };
    // Tall enough that the Tasks section is visible without scrolling.
    let text = render_text(&mut app, 120, 60);
    assert!(
        text.contains("cancel the selected non-terminal task"),
        "cancel help row missing: {text:?}"
    );
    assert!(
        text.contains("retry the selected terminal task"),
        "retry help row missing: {text:?}"
    );
    assert!(
        text.contains("workflow root"),
        "root cancel help row missing: {text:?}"
    );
}

#[test]
fn help_overlay_lists_task_error_key() {
    assert!(
        help_section_has_key("Tasks tab", "x"),
        "task-error help row missing"
    );
}

#[test]
fn status_bar_surfaces_a_task_command_notice() {
    let mut app = App::new();
    app.notice = Some("tasks.retry: task 'x' still has a live run".to_string());
    let text = render_text(&mut app, 200, 24);
    assert!(text.contains("tasks.retry"), "notice missing: {text:?}");
    assert!(text.contains("live run"), "notice text missing: {text:?}");
}

#[test]
fn workflow_overlay_renders_graph() {
    let mut app = App::new();
    app.popup = Popup::Workflow {
        scroll: 0,
        hscroll: 0,
    };
    app.workflow_lines = Some(vec![
        "┌────────┐  ┌──────────────┐".to_string(),
        "│ a      │  │ ghost        │".to_string(),
        "└────────┘  └──────────────┘".to_string(),
        "      \"spawn\"   \"needs\"".to_string(),
    ]);
    app.workflow_dot = Some("digraph workflow { }".to_string());
    app.workflow_path = Some("/data/workflow.dot".to_string());
    let text = render_text(&mut app, 100, 40);
    assert!(
        text.contains("Workflow"),
        "workflow title missing: {text:?}"
    );
    assert!(text.contains('┌'), "box drawing missing: {text:?}");
    assert!(text.contains("spawn"), "spawn label missing: {text:?}");
    assert!(text.contains("needs"), "needs label missing: {text:?}");
    assert!(
        !text.contains("digraph"),
        "raw DOT leaked into graph render: {text:?}"
    );
}

#[test]
fn workflow_overlay_falls_back_to_dot() {
    let mut app = App::new();
    app.popup = Popup::Workflow {
        scroll: 0,
        hscroll: 0,
    };
    app.workflow_dot =
        Some("digraph workflow {\n  \"a\" -> \"b\" [label=\"spawn\"];\n}".to_string());
    app.workflow_note = Some("structured graph unavailable; showing raw DOT".to_string());
    let text = render_text(&mut app, 100, 40);
    assert!(
        text.contains("structured graph unavailable"),
        "fallback note missing: {text:?}"
    );
    assert!(
        text.contains("digraph workflow"),
        "dot source missing: {text:?}"
    );
}

#[test]
fn workflow_overlay_renders_loading_state() {
    let mut app = App::new();
    app.popup = Popup::Workflow {
        scroll: 0,
        hscroll: 0,
    };
    let text = render_text(&mut app, 100, 24);
    assert!(
        text.contains("Loading workflow graph"),
        "loading placeholder missing: {text:?}"
    );
}

fn runtime_popup(root: uuid::Uuid, view: Option<favetto_core::workflow::WorkflowInspect>) -> Popup {
    let loading = view.is_none();
    Popup::WorkflowRuntime(crate::tui::app::WorkflowRuntime {
        root_id: root,
        view,
        error: None,
        selected: 0,
        loading,
    })
}

fn runtime_view(root: uuid::Uuid) -> favetto_core::workflow::WorkflowInspect {
    use favetto_core::workflow::{WorkflowInspect, WorkflowState, WorkflowTaskView};
    let running = uuid::Uuid::new_v4();
    WorkflowInspect {
        root_id: root,
        root_task: "root".to_string(),
        state: WorkflowState::Running,
        tasks: vec![
            WorkflowTaskView {
                id: running,
                name: "build".to_string(),
                status: TaskStatus::Running,
                attempt: 2,
                summary: None,
            },
            WorkflowTaskView {
                id: uuid::Uuid::new_v4(),
                name: "test".to_string(),
                status: TaskStatus::Failed,
                attempt: 1,
                summary: Some("agent exited 1".to_string()),
            },
        ],
        ready: vec![uuid::Uuid::new_v4()],
        running: vec![running],
        failed: vec![uuid::Uuid::new_v4()],
        blocked: Vec::new(),
    }
}

#[test]
fn runtime_workflow_overlay_renders_root_state_buckets_and_instances() {
    let mut app = App::new();
    let root = uuid::Uuid::new_v4();
    app.popup = runtime_popup(root, Some(runtime_view(root)));
    let text = render_text(&mut app, 120, 40);
    assert!(text.contains("Runtime workflow"), "{text:?}");
    for bucket in ["ready", "running", "failed", "blocked"] {
        assert!(text.contains(bucket), "bucket {bucket} missing: {text:?}");
    }
    assert!(text.contains("build"), "first instance missing: {text:?}");
    assert!(text.contains("test"), "second instance missing: {text:?}");
    assert!(text.contains("ATTEMPT"), "attempt column missing: {text:?}");
    assert!(text.contains("agent exited 1"), "summary missing: {text:?}");
}

#[test]
fn runtime_workflow_overlay_strips_repo_prefix_from_instance_names() {
    use favetto_core::workflow::{WorkflowInspect, WorkflowState, WorkflowTaskView};

    let mut app = App::new();
    let root = uuid::Uuid::new_v4();
    let running = uuid::Uuid::new_v4();
    let view = WorkflowInspect {
        root_id: root,
        root_task: "repo:my-repo/root".to_string(),
        state: WorkflowState::Running,
        tasks: vec![WorkflowTaskView {
            id: running,
            name: "repo:my-repo/build".to_string(),
            status: TaskStatus::Running,
            attempt: 1,
            summary: None,
        }],
        ready: Vec::new(),
        running: vec![running],
        failed: Vec::new(),
        blocked: Vec::new(),
    };
    app.popup = runtime_popup(root, Some(view));
    let text = render_text(&mut app, 120, 40);
    assert!(text.contains("build"), "bare name missing: {text:?}");
    assert!(
        !text.contains("repo:my-repo/build"),
        "storage identity must not leak: {text:?}"
    );
}

#[test]
fn runtime_workflow_overlay_renders_loading_state() {
    let mut app = App::new();
    app.popup = runtime_popup(uuid::Uuid::new_v4(), None);
    let text = render_text(&mut app, 100, 40);
    assert!(
        text.contains("Loading workflow.inspect"),
        "loading placeholder missing: {text:?}"
    );
}

#[test]
fn help_overlay_lists_runtime_inspector_key() {
    let text: String = help_lines(Theme::dark())
        .iter()
        .flat_map(|line| line.spans.iter())
        .map(|span| span.content.to_string())
        .collect::<Vec<_>>()
        .join("");
    assert!(
        text.contains("runtime workflow"),
        "runtime inspector help row missing: {text:?}"
    );
}

#[test]
fn status_shows_muted_sound_badge() {
    let mut app = App::new();
    app.sound_enabled = true;
    app.sound_muted = true;
    let text = render_text(&mut app, 140, 24);
    assert!(text.contains("muted"), "mute badge missing: {text:?}");

    app.sound_muted = false;
    let text = render_text(&mut app, 140, 24);
    assert!(!text.contains("muted"), "stale mute badge: {text:?}");
}

#[test]
fn status_bar_surfaces_agent_errors() {
    let mut app = App::new();
    app.agent_error = Some("no agent sessions to switch to".to_string());
    let text = render_text(&mut app, 140, 24);
    assert!(text.contains("agent:"), "agent error missing: {text:?}");
    assert!(
        text.contains("no agent sessions"),
        "agent error text missing: {text:?}"
    );
}

#[test]
fn session_picker_renders_each_session() {
    let mut app = App::new();
    app.open_sessions(vec![
        picker("s1", "opencode", false, true),
        picker("s2", "pi", true, false),
    ]);
    let text = render_text(&mut app, 100, 24);
    assert!(text.contains("Ctrl+O"), "picker title missing: {text:?}");
    assert!(text.contains("opencode"), "first agent missing: {text:?}");
    assert!(text.contains("pi"), "second agent missing: {text:?}");
    assert!(
        text.contains("headless"),
        "headless state missing: {text:?}"
    );
}

#[test]
fn session_picker_renders_activity_and_usage() {
    let mut app = App::new();
    let mut agent = picker("s1", "opencode", false, true);
    agent.activity = Some(favetto_core::model::AgentActivity::Waiting {
        request: favetto_core::model::InputRequest {
            id: "perm_1".to_string(),
            kind: favetto_core::model::AwaitingInputKind::Permission,
            message: "Allow?".to_string(),
            options: Vec::new(),
            allow_always: false,
            form: None,
        },
    });
    agent.usage = Some(favetto_core::model::AgentUsage {
        input_tokens: 900,
        cost_usd: Some(0.25),
        ..Default::default()
    });
    app.open_sessions(vec![agent]);

    let text = render_text(&mut app, 120, 24);
    assert!(text.contains("waiting"), "activity missing: {text:?}");
    assert!(text.contains("900/0 tok"), "token detail missing: {text:?}");
    assert!(text.contains("$0.2500"), "cost detail missing: {text:?}");
}

#[test]
fn tasks_table_renders_activity_and_usage_cells() {
    let mut app = App::new();
    let id = uuid::Uuid::new_v4();
    let mut task = geom_task("agent-task");
    task.id = id;
    app.tasks = vec![task];

    let mut agent = session("s1", "opencode", false, true);
    agent.task_id = Some(id.to_string());
    agent.activity = Some(favetto_core::model::AgentActivity::Tool {
        name: "bash".to_string(),
        description: None,
    });
    agent.usage = Some(favetto_core::model::AgentUsage {
        input_tokens: 1500,
        output_tokens: 20,
        cost_usd: Some(0.5),
        ..Default::default()
    });
    app.set_agent_sessions(vec![agent]);

    // Wide enough that every fixed column fits: the Tasks table now carries the
    // REPO and STARTED/DURATION columns, so at 120 it would be compressed.
    let text = render_text(&mut app, 200, 24);
    assert!(
        text.contains("ACTIVITY"),
        "activity header missing: {text:?}"
    );
    assert!(text.contains("TOKEN"), "token header missing: {text:?}");
    assert!(text.contains("COST"), "cost header missing: {text:?}");
    assert!(!text.contains("USAGE"), "stale usage header: {text:?}");
    assert!(text.contains("tool: bash"), "activity missing: {text:?}");
    assert!(text.contains("1.5k/20 tok"), "token cell missing: {text:?}");
    assert!(text.contains("$0.5000"), "cost cell missing: {text:?}");
}

#[test]
fn reply_popup_renders_message_and_options() {
    let mut app = App::new();
    let request = favetto_core::model::InputRequest {
        id: "perm_1".to_string(),
        kind: favetto_core::model::AwaitingInputKind::Permission,
        message: "Allow bash to run tests?".to_string(),
        options: vec!["Allow once".to_string(), "Reject".to_string()],
        allow_always: true,
        form: None,
    };
    app.popup = Popup::Reply(ReplyPrompt::new("s1".to_string(), request));

    let text = render_text(&mut app, 100, 30);
    assert!(text.contains("Ctrl+R"), "title missing: {text:?}");
    assert!(
        text.contains("Allow bash to run tests?"),
        "message missing: {text:?}"
    );
    assert!(text.contains("Allow once"), "option missing: {text:?}");
    assert!(text.contains("Reject"), "option missing: {text:?}");
}

#[test]
fn elicitation_popup_renders_editing_and_review_without_values_in_the_feed() {
    use favetto_core::elicitation::{
        ElicitationField, ElicitationFieldKind, ElicitationForm, ElicitationRequest,
    };

    let request = ElicitationRequest {
        id: "acp-elic-1".to_string(),
        agent: "codex".to_string(),
        tool_call_id: None,
        message: "Configure the deployment".to_string(),
        form: ElicitationForm {
            title: Some("Deploy".to_string()),
            description: Some("Review before sending".to_string()),
            fields: vec![
                ElicitationField {
                    name: "name".to_string(),
                    title: Some("Name".to_string()),
                    description: None,
                    required: true,
                    kind: ElicitationFieldKind::String {
                        default: Some("api".to_string()),
                        min_length: None,
                        max_length: None,
                        format: None,
                    },
                },
                ElicitationField {
                    name: "tls".to_string(),
                    title: Some("TLS".to_string()),
                    description: None,
                    required: false,
                    kind: ElicitationFieldKind::Boolean {
                        default: Some(true),
                    },
                },
            ],
        },
    };
    let mut prompt = ElicitationPrompt::new("s1".to_string(), request);
    let mut app = App::new();
    app.popup = Popup::Elicitation(prompt.clone());
    let text = render_text(&mut app, 100, 30);
    assert!(
        text.contains("requested by codex"),
        "agent missing: {text:?}"
    );
    assert!(text.contains("Name"), "field missing: {text:?}");
    assert!(
        text.contains("Review before sending"),
        "description missing: {text:?}"
    );

    prompt.stage = ElicitationStage::Review;
    app.popup = Popup::Elicitation(prompt);
    let text = render_text(&mut app, 100, 30);
    assert!(
        text.contains("Review before sending"),
        "review missing: {text:?}"
    );
    assert!(text.contains("Submit"), "submit missing: {text:?}");
    assert!(text.contains("Decline"), "decline missing: {text:?}");
    assert!(text.contains("Cancel"), "cancel missing: {text:?}");
}

#[test]
fn confirm_popup_renders_message_and_keys() {
    let mut app = App::new();
    app.popup = Popup::Confirm(ConfirmPrompt {
        title: " Cancel task ",
        message: vec!["Cancel task 'stuck' (attempt 2)?".to_string()],
        method: favetto_core::rpc::method::TASKS_CANCEL,
        params: serde_json::json!({ "id": uuid::Uuid::nil() }),
    });

    let text = render_text(&mut app, 100, 30);
    assert!(text.contains("Cancel task"), "title missing: {text:?}");
    assert!(text.contains("attempt 2"), "message missing: {text:?}");
    assert!(text.contains("confirm"), "footer missing: {text:?}");
}

#[test]
fn status_bar_hints_ctrl_r_for_a_pending_prompt() {
    let mut app = App::new();
    app.agent_session_id = Some("s1".to_string());
    let mut agent = session("s1", "opencode", false, true);
    agent.activity = Some(favetto_core::model::AgentActivity::Waiting {
        request: favetto_core::model::InputRequest {
            id: "perm_1".to_string(),
            kind: favetto_core::model::AwaitingInputKind::Permission,
            message: "Allow?".to_string(),
            options: Vec::new(),
            allow_always: false,
            form: None,
        },
    });
    app.set_agent_sessions(vec![agent]);

    let text = render_text(&mut app, 220, 24);
    assert!(text.contains("[Ctrl+R] answer"), "hint missing: {text:?}");
}

#[test]
fn agent_tab_marks_a_headless_session_read_only() {
    let mut app = App::new();
    app.tab = Tab::Agent;
    app.open_agent(session("s1", "pi", true, true), b"");
    let text = render_text(&mut app, 100, 24);
    assert!(
        text.contains("read-only"),
        "read-only note missing: {text:?}"
    );
    assert!(text.contains("Ctrl+O"), "sessions hint missing: {text:?}");
}

/// A headless run with no interactive view renders its structured state, never
/// the machine PTY's raw JSON event stream.
#[test]
fn agent_tab_renders_structured_state_not_headless_json() {
    let mut app = App::new();
    app.tab = Tab::Agent;
    let mut headless = session("s1", "opencode", true, true);
    // A non-ACP headless run keeps the structured state snapshot.
    headless.backend = favetto_core::model::AgentBackend::Pty;
    headless.activity = Some(favetto_core::model::AgentActivity::Tool {
        name: "bash".to_string(),
        description: None,
    });
    headless.usage = Some(favetto_core::model::AgentUsage {
        input_tokens: 1500,
        output_tokens: 20,
        cost_usd: Some(0.5),
        ..Default::default()
    });
    headless.session_id = Some("ses_1".to_string());
    // Feed the raw JSON the headless PTY would carry: it must not be rendered.
    app.open_agent(
        headless,
        br#"{"sessionID":"ses_1","type":"text","part":{"text":"hi"}}"#,
    );

    let text = render_text(&mut app, 100, 24);
    assert!(
        text.contains("Running headless"),
        "structured heading missing: {text:?}"
    );
    assert!(text.contains("tool: bash"), "activity missing: {text:?}");
    assert!(text.contains("Token"), "token label missing: {text:?}");
    assert!(text.contains("Cost"), "cost label missing: {text:?}");
    assert!(
        text.contains("1.5k/20 tok"),
        "token detail missing: {text:?}"
    );
    assert!(text.contains("$0.5000"), "cost detail missing: {text:?}");
    assert!(
        !text.contains("sessionID") && !text.contains("part"),
        "raw JSON leaked into the panel: {text:?}"
    );
}

#[test]
fn agent_tab_renders_acp_messages_thinking_and_tool_cards() {
    use favetto_core::model::{
        AgentStateEvent, MessageRole, ToolCallDetail, ToolCallStatus, ToolKind,
    };

    let mut app = App::new();
    app.tab = Tab::Agent;
    app.open_agent(session("s1", "opencode", false, true), b"");
    app.agent_event(
        "s1",
        &AgentStateEvent::TextDelta {
            role: MessageRole::Assistant,
            text: "Here is the answer.".to_string(),
        },
    );
    app.agent_event(
        "s1",
        &AgentStateEvent::ToolStarted {
            id: "call-1".to_string(),
            name: "read".to_string(),
            input: serde_json::json!({ "path": "src/lib.rs" }),
            detail: Some(Box::new(ToolCallDetail {
                name: Some("read".to_string()),
                title: Some("Read file".to_string()),
                kind: Some(ToolKind::Read),
                status: Some(ToolCallStatus::InProgress),
                input: Some(serde_json::json!({ "path": "src/lib.rs" })),
                ..Default::default()
            })),
        },
    );
    app.agent_event(
        "s1",
        &AgentStateEvent::ToolFinished {
            id: "call-1".to_string(),
            name: "read".to_string(),
            ok: true,
            output: Some(serde_json::json!("file contents")),
            detail: None,
        },
    );
    app.agent_event(
        "s1",
        &AgentStateEvent::ReasoningDelta {
            text: "a private thought".to_string(),
        },
    );

    let text = render_text(&mut app, 100, 30);
    assert!(
        text.contains("Here is the answer."),
        "message missing: {text:?}"
    );
    assert!(text.contains("Read file"), "tool title missing: {text:?}");
    assert!(text.contains("completed"), "status missing: {text:?}");
    assert!(
        text.contains("Thinking"),
        "thinking header missing: {text:?}"
    );
    assert!(
        text.contains("streaming…"),
        "stream marker missing: {text:?}"
    );
    assert!(
        !text.contains("file contents"),
        "tool detail leaked folded: {text:?}"
    );
    assert!(
        !text.contains("a private thought"),
        "thought body leaked folded: {text:?}"
    );

    // Select and expand the tool: its input and output become visible.
    app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL));
    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::empty()));
    // The trailing thought is the last foldable row; move up to the tool.
    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::empty()));
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
    let expanded = render_text(&mut app, 100, 30);
    assert!(
        expanded.contains("Input"),
        "input section missing: {expanded:?}"
    );
    assert!(
        expanded.contains("src/lib.rs"),
        "input missing: {expanded:?}"
    );
    assert!(
        expanded.contains("file contents"),
        "output missing: {expanded:?}"
    );
}

#[test]
fn agent_tab_renders_the_plan_checklist_and_command_composer() {
    use favetto_core::model::{
        AgentCommand, AgentPlanEntry, AgentPlanPriority, AgentPlanStatus, AgentStateEvent,
    };

    let mut app = App::new();
    app.tab = Tab::Agent;
    app.open_agent(session("s1", "opencode", false, true), b"");
    app.agent_event(
        "s1",
        &AgentStateEvent::Plan {
            entries: vec![
                AgentPlanEntry {
                    content: "Read the issue".to_string(),
                    priority: AgentPlanPriority::High,
                    status: AgentPlanStatus::Completed,
                },
                AgentPlanEntry {
                    content: "Write the fix".to_string(),
                    priority: AgentPlanPriority::Medium,
                    status: AgentPlanStatus::InProgress,
                },
                AgentPlanEntry {
                    content: "Run tests".to_string(),
                    priority: AgentPlanPriority::Low,
                    status: AgentPlanStatus::Pending,
                },
            ],
        },
    );
    app.agent_event(
        "s1",
        &AgentStateEvent::AvailableCommands {
            commands: vec![
                AgentCommand {
                    name: "web".to_string(),
                    description: "Search the web".to_string(),
                    input_hint: Some("query".to_string()),
                },
                AgentCommand {
                    name: "test".to_string(),
                    description: "Run tests".to_string(),
                    input_hint: None,
                },
            ],
        },
    );
    app.agent_prompt = "/web".to_string();

    let text = render_text(&mut app, 100, 32);
    assert!(text.contains("Plan · 1/3"), "plan header missing: {text:?}");
    assert!(text.contains("[x] Read the issue"), "completed row missing");
    assert!(text.contains("(!)"), "high priority marker missing");
    assert!(
        text.contains("[>] Write the fix"),
        "in-progress row missing"
    );
    assert!(text.contains("[ ] Run tests"), "pending row missing");
    assert!(text.contains("/web"), "command completion missing");
    assert!(
        text.contains("Search the web"),
        "command description missing"
    );
    assert!(text.contains("query"), "input hint missing");
}

#[test]
fn agent_feed_keyboard_selection_is_visible_without_colour() {
    use favetto_core::model::AgentStateEvent;

    let mut app = App::with_theme(Theme::monochrome());
    app.tab = Tab::Agent;
    app.open_agent(session("s1", "opencode", false, true), b"");
    app.agent_event(
        "s1",
        &AgentStateEvent::ReasoningDelta {
            text: "a thought".to_string(),
        },
    );

    // Ctrl+Y hands the keyboard to favetto; Up selects the last foldable row.
    app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL));
    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::empty()));
    assert!(app.agent_feed_selected.is_some());

    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| draw(f, &mut app)).unwrap();

    let area = app.agent_area.expect("agent area recorded during draw");
    let buffer = terminal.backend().buffer();
    let reversed = (area.top()..area.bottom()).any(|y| {
        (area.left()..area.right()).any(|x| {
            buffer
                .cell((x, y))
                .is_some_and(|cell| cell.modifier.contains(Modifier::REVERSED))
        })
    });
    assert!(
        reversed,
        "selected feed row must be visible without colour: {:?}",
        render_text(&mut app, 80, 24)
    );
}

#[test]
fn agent_tab_renders_unknown_tool_values_with_a_neutral_fallback() {
    use favetto_core::model::{AgentStateEvent, ToolCallDetail, ToolCallStatus, ToolKind};

    let mut app = App::new();
    app.tab = Tab::Agent;
    app.open_agent(session("s1", "opencode", false, true), b"");
    app.agent_event(
        "s1",
        &AgentStateEvent::ToolStarted {
            id: "call-1".to_string(),
            name: "mystery".to_string(),
            input: serde_json::json!({}),
            detail: Some(Box::new(ToolCallDetail {
                kind: Some(ToolKind::Other),
                status: Some(ToolCallStatus::Unknown),
                ..Default::default()
            })),
        },
    );
    let text = render_text(&mut app, 100, 24);
    assert!(text.contains("mystery"), "tool name missing: {text:?}");
    assert!(text.contains("unknown"), "neutral status missing: {text:?}");
    assert!(text.contains('•'), "neutral kind icon missing: {text:?}");
}

#[test]
fn agent_tab_keeps_pty_terminal_rendering() {
    let mut app = App::new();
    app.tab = Tab::Agent;
    let mut pty = session("pty", "pi", false, true);
    pty.backend = favetto_core::model::AgentBackend::Pty;
    app.open_agent(pty, b"pty terminal output");
    let text = render_text(&mut app, 100, 24);
    assert!(
        text.contains("pty terminal output"),
        "PTY screen missing: {text:?}"
    );
    assert!(!text.contains("Waiting for the agent's first event"));
}

#[test]
fn help_overlay_lists_session_picker() {
    let mut app = App::new();
    app.popup = Popup::Help { scroll: 0 };
    let text = render_text(&mut app, 100, 40);
    assert!(
        text.contains("Ctrl+O"),
        "session picker help row missing: {text:?}"
    );
}

#[test]
fn help_overlay_renders_on_small_terminal() {
    let mut app = App::new();
    app.popup = Popup::Help { scroll: 0 };
    // Must not panic when the overlay is larger than the terminal.
    let _ = render_text(&mut app, 20, 6);
}

#[test]
fn help_overlay_scrolls_to_later_content() {
    let mut app = App::new();
    app.popup = Popup::Help { scroll: u16::MAX };
    let text = render_text(&mut app, 100, 12);
    assert!(
        text.contains("(Agent) wheel/click"),
        "late section missing: {text:?}"
    );
    assert!(
        !text.contains("Global"),
        "early section still shown: {text:?}"
    );
}

#[test]
fn agent_tab_renders_terminal_screen() {
    let mut app = App::new();
    app.tab = Tab::Agent;
    app.agent_session_id = Some("s1".into());
    app.agent_name = Some("demo".into());
    app.agent_running = true;
    app.term.process(b"hello agent");

    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| draw(f, &mut app)).unwrap();

    let buffer = terminal.backend().buffer();
    let area = *buffer.area();
    let mut text = String::new();
    for y in 0..area.height {
        for x in 0..area.width {
            if let Some(cell) = buffer.cell((x, y)) {
                text.push_str(cell.symbol());
            }
        }
    }
    assert!(
        text.contains("hello agent"),
        "screen not rendered: {text:?}"
    );
}

#[test]
fn catalog_preview_renders_task_markdown() {
    use super::super::app::CatalogEntry;

    let mut app = App::new();
    app.tab = Tab::Catalog;
    app.catalog = vec![CatalogEntry {
        name: "demo".to_string(),
        agent: Some("opencode".to_string()),
        provider: None,
        model: Some("deepseek-v4-flash".to_string()),
        cwd: None,
        schedule: None,
        kind: String::new(),
        needs: None,
        vars: Vec::new(),
        prompt: String::new(),
        repo: None,
    }];
    app.catalog_preview = Some((
        "demo".to_string(),
        "agent = \"opencode\"\n---\n# Heading\n\n- item\n".to_string(),
    ));

    let backend = TestBackend::new(100, 30);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| draw(f, &mut app)).unwrap();

    let buffer = terminal.backend().buffer();
    let area = *buffer.area();
    let mut text = String::new();
    for y in 0..area.height {
        for x in 0..area.width {
            if let Some(cell) = buffer.cell((x, y)) {
                text.push_str(cell.symbol());
            }
        }
    }
    assert!(text.contains("Preview"), "preview title missing: {text:?}");
    assert!(
        text.contains("Heading"),
        "rendered heading missing: {text:?}"
    );
    assert!(text.contains("item"), "rendered list missing: {text:?}");
}

#[test]
fn catalog_preview_scrolls_to_later_content() {
    use super::super::app::CatalogEntry;

    let mut app = App::new();
    app.tab = Tab::Catalog;
    app.catalog = vec![CatalogEntry {
        name: "demo".to_string(),
        agent: None,
        provider: None,
        model: None,
        cwd: None,
        schedule: None,
        kind: String::new(),
        needs: None,
        vars: Vec::new(),
        prompt: String::new(),
        repo: None,
    }];
    let mut markdown = String::new();
    for i in 0..80 {
        markdown.push_str(&format!("line {i}\n"));
    }
    app.catalog_preview = Some(("demo".to_string(), markdown));

    let backend = TestBackend::new(100, 15);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| draw(f, &mut app)).unwrap();
    assert!(
        app.catalog_preview_max_scroll > 0,
        "content should overflow the pane"
    );

    app.catalog_preview_scroll = app.catalog_preview_max_scroll;
    terminal.draw(|f| draw(f, &mut app)).unwrap();

    let buffer = terminal.backend().buffer();
    let area = *buffer.area();
    let mut text = String::new();
    for y in 0..area.height {
        for x in 0..area.width {
            if let Some(cell) = buffer.cell((x, y)) {
                text.push_str(cell.symbol());
            }
        }
    }
    assert!(
        text.contains("line 79"),
        "scrolled content missing: {text:?}"
    );
}

#[test]
fn catalog_docks_preview_at_half_width_when_wide() {
    let mut app = App::new();
    app.tab = Tab::Catalog;
    app.catalog = vec![catalog_entry("demo")];
    app.catalog_preview = Some(("demo".to_string(), "# Heading\n".to_string()));

    let _ = render_text(&mut app, 120, 30);
    let area = app.catalog_preview_area.expect("preview pane rect");
    // The content spans the full 120 columns, so a 50/50 split starts at 60.
    assert_eq!(area.x, 60, "preview should start at the midpoint");
    assert_eq!(area.width, 60, "preview should take half the width");
}

#[test]
fn catalog_preview_hidden_takes_no_space() {
    let mut app = App::new();
    app.tab = Tab::Catalog;
    app.set_catalog(vec![catalog_entry("pipelines/plan")]);
    app.catalog_preview = Some(("pipelines/plan".to_string(), "# Heading\n".to_string()));
    app.catalog_preview_visible = false;

    let text = render_text(&mut app, 120, 30);
    assert!(text.contains("Catalog"), "catalog tree missing: {text:?}");
    assert!(
        !text.contains("Preview"),
        "hidden preview should not render: {text:?}"
    );
    assert!(
        app.catalog_preview_area.is_none(),
        "hidden preview must clear its hit-test rect"
    );
}

#[test]
fn catalog_preview_floats_when_narrow() {
    let mut app = App::new();
    app.tab = Tab::Catalog;
    app.set_catalog(vec![catalog_entry("demo")]);
    app.catalog_preview = Some(("demo".to_string(), "# Heading\n".to_string()));

    // Below the dock threshold the tree stays full-width and the preview
    // floats centered above it.
    let text = render_text(&mut app, CATALOG_PREVIEW_DOCK_MIN_WIDTH - 1, 30);
    assert!(text.contains("Catalog"), "catalog tree missing: {text:?}");
    assert!(
        text.contains("Preview"),
        "floating preview missing: {text:?}"
    );
    assert!(
        text.contains("Heading"),
        "preview content missing: {text:?}"
    );
    let area = app.catalog_preview_area.expect("preview pane rect");
    assert!(
        area.width < CATALOG_PREVIEW_DOCK_MIN_WIDTH,
        "floating preview should be inset: {area:?}"
    );
    assert!(
        area.x > 0,
        "floating preview should be centered horizontally: {area:?}"
    );
}

#[test]
fn floating_preview_captures_wheel_over_drawn_rect() {
    use ratatui::crossterm::event::{KeyModifiers, MouseEvent, MouseEventKind};

    let mut app = App::new();
    app.tab = Tab::Catalog;
    app.set_catalog(vec![
        catalog_entry("a"),
        catalog_entry("b"),
        catalog_entry("c"),
        catalog_entry("d"),
    ]);
    let long = (0..80).map(|i| format!("line {i}\n")).collect::<String>();
    app.catalog_preview = Some(("a".to_string(), long));
    app.catalog_selected = 0;

    // Draw at a width below the dock threshold: the preview floats over the
    // tree, so `catalog_preview_area` is inside `catalog_geom.inner`.
    let _ = render_text(&mut app, CATALOG_PREVIEW_DOCK_MIN_WIDTH - 1, 30);
    let preview = app.catalog_preview_area.expect("floating preview rect");
    let before = app.catalog_selected;

    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: preview.x + 1,
        row: preview.y + 1,
        modifiers: KeyModifiers::empty(),
    });

    assert_eq!(app.catalog_selected, before, "tree must not move");
    assert_eq!(app.catalog_preview_scroll, 3);
}

/// A catalog entry with just a name (all optional fields unset).
fn catalog_entry(name: &str) -> super::super::app::CatalogEntry {
    super::super::app::CatalogEntry {
        name: name.to_string(),
        agent: None,
        provider: None,
        model: None,
        cwd: None,
        schedule: None,
        kind: String::new(),
        needs: None,
        vars: Vec::new(),
        prompt: String::new(),
        repo: None,
    }
}

#[test]
fn catalog_renders_folder_and_task_icons() {
    let mut app = App::new();
    app.tab = Tab::Catalog;
    app.set_catalog(vec![
        catalog_entry("triage"),
        catalog_entry("pipelines/plan"),
    ]);

    let text = render_text(&mut app, 100, 30);
    assert!(text.contains("Catalog"), "catalog title missing: {text:?}");
    assert!(text.contains("pipelines"), "folder label missing: {text:?}");
    assert!(text.contains("plan"), "task label missing: {text:?}");
    assert!(
        text.contains(FOLDER_OPEN),
        "open-folder icon missing: {text:?}"
    );
    assert!(text.contains(TASK_ICON), "task icon missing: {text:?}");
}

#[test]
fn collapsed_folder_hides_task_in_render() {
    let mut app = App::new();
    app.tab = Tab::Catalog;
    app.set_catalog(vec![catalog_entry("pipelines/plan")]);
    app.catalog_collapsed.insert("pipelines".to_string());

    let text = render_text(&mut app, 100, 30);
    assert!(
        text.contains("pipelines"),
        "collapsed folder label missing: {text:?}"
    );
    assert!(
        text.contains(FOLDER_CLOSED),
        "closed-folder icon missing: {text:?}"
    );
    assert!(
        !text.contains("plan"),
        "collapsed folder should hide its task: {text:?}"
    );
}

#[test]
fn events_tab_renders_payload_panel() {
    use favetto_core::model::{Event, EventKind};

    let mut app = App::new();
    app.tab = Tab::Events;
    app.ingest_event(Event {
        id: 1,
        kind: EventKind::Unknown,
        payload: serde_json::json!({ "hello": "world", "n": 3 }),
        created_at: Timestamp::now(),
    });

    let backend = TestBackend::new(100, 30);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| draw(f, &mut app)).unwrap();

    let buffer = terminal.backend().buffer();
    let area = *buffer.area();
    let mut text = String::new();
    for y in 0..area.height {
        for x in 0..area.width {
            if let Some(cell) = buffer.cell((x, y)) {
                text.push_str(cell.symbol());
            }
        }
    }
    assert!(text.contains("Payload"), "payload title missing: {text:?}");
    assert!(text.contains("hello"), "payload key missing: {text:?}");
    assert!(text.contains("world"), "payload value missing: {text:?}");
}

fn geom_task(name: &str) -> favetto_core::model::Task {
    use favetto_core::model::TaskStatus;
    favetto_core::model::Task {
        id: uuid::Uuid::new_v4(),
        name: name.to_string(),
        status: TaskStatus::Pending,
        attempt: 0,
        input: serde_json::json!({}),
        output: None,
        dedupe_key: None,
        created_at: Timestamp::now(),
        started_at: None,
        finished_at: None,
        error: None,
        failure: None,
        session_id: None,
        session_title: None,
        parent_id: None,
        root_id: None,
        interactive: false,
        agent: None,
        provider: None,
        model: None,
        latest_usage: None,
    }
}

#[test]
fn drawn_tasks_record_geometry_and_offset() {
    let mut app = App::new();
    app.tab = Tab::Tasks;
    app.tasks = (0..100).map(|i| geom_task(&format!("t{i}"))).collect();
    app.tasks_selected = 50;

    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| draw(f, &mut app)).unwrap();

    let geom = app.tasks_geom;
    assert_eq!(geom.len, 100);
    assert!(geom.offset > 0, "the window should scroll to the selection");
    assert!(geom.inner.y > 0, "the rows area sits below the header");

    // Round-trip: the selected data row's screen row maps back to it.
    let screen_row = geom.inner.y + (50 - geom.offset) as u16;
    assert_eq!(geom.row_at(screen_row, geom.inner.x), Some(50));
}

#[test]
fn drawn_schedules_and_notifications_record_geometry() {
    use favetto_core::model::{NotificationRecord, Schedule};

    let mut app = App::new();
    app.tab = Tab::Scheduler;
    app.schedules = vec![Schedule {
        id: "s1".to_string(),
        cron: "* * * * *".to_string(),
        task: "t".to_string(),
        input: serde_json::json!({}),
        enabled: true,
        last_run: None,
        next_run: None,
    }];
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| draw(f, &mut app)).unwrap();
    assert_eq!(app.schedules_geom.len, 1);
    assert_eq!(app.schedules_geom.offset, 0);
    assert!(
        app.schedules_geom
            .row_at(app.schedules_geom.inner.y, app.schedules_geom.inner.x)
            == Some(0)
    );

    app.tab = Tab::Notifications;
    app.notifications = vec![NotificationRecord {
        id: 1,
        channel: "cli".to_string(),
        subject: "s".to_string(),
        body: "b".to_string(),
        status: "ok".to_string(),
        sent_at: Timestamp::now(),
    }];
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| draw(f, &mut app)).unwrap();
    assert_eq!(app.notifications_geom.len, 1);
    assert_eq!(app.notifications_geom.offset, 0);
}

#[test]
fn format_next_run_renders_buckets() {
    use time::Duration;

    let now = Timestamp::now();
    assert_eq!(format_next_run(false, Some(now), now), "disabled");
    assert_eq!(format_next_run(true, None, now), "—");
    assert_eq!(
        format_next_run(true, Some(now + Duration::seconds(45)), now),
        "in 45s"
    );
    assert_eq!(
        format_next_run(
            true,
            Some(now + Duration::seconds(3 * 3_600 + 12 * 60)),
            now
        ),
        "in 3h 12m"
    );
    assert_eq!(
        format_next_run(
            true,
            Some(now + Duration::seconds(2 * 86_400 + 4 * 3_600)),
            now
        ),
        "in 2d 4h"
    );
    // A skewed clock (next run already past) degrades to `in 0s`.
    assert_eq!(
        format_next_run(true, Some(now - Duration::seconds(5)), now),
        "in 0s"
    );
}

#[test]
fn schedules_tab_renders_next_run_countdown() {
    use favetto_core::model::Schedule;
    use time::Duration;

    let mut app = App::new();
    app.tab = Tab::Scheduler;
    app.schedules = vec![
        Schedule {
            id: "soon".to_string(),
            cron: "0 0 8 * * *".to_string(),
            task: "t".to_string(),
            input: serde_json::json!({}),
            enabled: true,
            last_run: None,
            next_run: Some(Timestamp::now() + Duration::minutes(90)),
        },
        Schedule {
            id: "off".to_string(),
            cron: "0 0 8 * * *".to_string(),
            task: "t".to_string(),
            input: serde_json::json!({}),
            enabled: false,
            last_run: None,
            next_run: None,
        },
    ];
    let text = render_text(&mut app, 140, 24);
    assert!(text.contains("NEXT RUN"), "header missing: {text:?}");
    assert!(text.contains("in 1h"), "countdown missing: {text:?}");
    assert!(
        text.contains("disabled"),
        "disabled label missing: {text:?}"
    );
}

#[test]
fn task_vars_popup_renders_prompts_and_task_name() {
    use crate::tasks::{TaskVar, VarType};

    let mut app = App::new();
    app.popup = Popup::TaskVars(TaskVarsForm {
        task: "open_github_issue".to_string(),
        vars: vec![TaskVar {
            name: "issue_description".to_string(),
            prompt: "Describe the issue".to_string(),
            default: Some("placeholder".to_string()),
            required: true,
            multiline: true,
            var_type: VarType::String,
            choices: None,
        }],
        current: 0,
        values: vec![TextBuffer::new("placeholder")],
        choice_selected: vec![0],
        show_overrides: false,
        agent: TextBuffer::default(),
        provider: TextBuffer::default(),
        model: TextBuffer::default(),
        error: None,
    });
    let text = render_text(&mut app, 100, 30);
    assert!(text.contains("Task input"), "title missing: {text:?}");
    assert!(
        text.contains("open_github_issue"),
        "task name missing: {text:?}"
    );
    assert!(
        text.contains("Describe the issue"),
        "prompt missing: {text:?}"
    );
    assert!(text.contains("placeholder"), "default missing: {text:?}");
}

#[test]
fn task_vars_popup_keeps_cursor_visible_for_long_multiline_value() {
    use crate::tasks::{TaskVar, VarType};

    let mut value = (0..30)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    value.push_str("\nZZZTAILZZZ");

    let mut app = App::new();
    app.popup = Popup::TaskVars(TaskVarsForm {
        task: "open_github_issue".to_string(),
        vars: vec![TaskVar {
            name: "body".to_string(),
            prompt: "Body".to_string(),
            default: None,
            required: true,
            multiline: true,
            var_type: VarType::String,
            choices: None,
        }],
        current: 0,
        values: vec![TextBuffer::new(value)],
        choice_selected: vec![0],
        show_overrides: false,
        agent: TextBuffer::default(),
        provider: TextBuffer::default(),
        model: TextBuffer::default(),
        error: None,
    });

    let text = render_text(&mut app, 80, 24);
    assert!(text.contains('█'), "cursor missing: {text:?}");
    assert!(text.contains("ZZZTAILZZZ"), "tail clipped: {text:?}");
    assert!(text.contains("Ctrl+Enter"), "footer not docked: {text:?}");
}

#[test]
fn task_vars_short_value_keeps_fixed_height() {
    use crate::tasks::{TaskVar, VarType};

    let mut app = App::new();
    app.popup = Popup::TaskVars(TaskVarsForm {
        task: "open_github_issue".to_string(),
        vars: vec![TaskVar {
            name: "title".to_string(),
            prompt: "Title".to_string(),
            default: Some("hi".to_string()),
            required: true,
            multiline: false,
            var_type: VarType::String,
            choices: None,
        }],
        current: 0,
        values: vec![TextBuffer::new("hi")],
        choice_selected: vec![0],
        show_overrides: false,
        agent: TextBuffer::default(),
        provider: TextBuffer::default(),
        model: TextBuffer::default(),
        error: None,
    });

    let theme = app.theme;
    let backend = TestBackend::new(100, 40);
    let mut terminal = Terminal::new(backend).unwrap();
    let mut rect = Rect::new(0, 0, 0, 0);
    if let Popup::TaskVars(form) = &app.popup {
        terminal
            .draw(|f| rect = draw_task_vars(f, form, theme))
            .unwrap();
    } else {
        panic!("expected task vars popup");
    }
    assert_eq!(rect.height, 7, "short var height changed: {rect:?}");

    let text = render_text(&mut app, 100, 40);
    assert!(text.contains('█'), "cursor missing: {text:?}");
    assert!(text.contains("hi"), "value missing: {text:?}");
}

#[test]
fn task_vars_renders_caret_in_the_middle_of_a_value() {
    use crate::tasks::{TaskVar, VarType};

    let mut buffer = TextBuffer::new("abcd");
    buffer.move_left(); // caret before the trailing 'd'
    let mut app = App::new();
    app.popup = Popup::TaskVars(TaskVarsForm {
        task: "issue".to_string(),
        vars: vec![TaskVar {
            name: "title".to_string(),
            prompt: "Title".to_string(),
            default: None,
            required: true,
            multiline: false,
            var_type: VarType::String,
            choices: None,
        }],
        current: 0,
        values: vec![buffer],
        choice_selected: vec![0],
        show_overrides: false,
        agent: TextBuffer::default(),
        provider: TextBuffer::default(),
        model: TextBuffer::default(),
        error: None,
    });
    let text = render_text(&mut app, 100, 40);
    assert!(text.contains("abc█d"), "caret not mid-line: {text:?}");
}

#[test]
fn form_renders_caret_in_the_middle_of_the_input() {
    use super::super::app::FormKind;

    let mut input = TextBuffer::new("abcd");
    input.move_left(); // caret before the trailing 'd'
    let mut app = App::new();
    app.popup = Popup::Form(Form {
        kind: FormKind::AddTask,
        title: "Add task to catalog",
        fields: vec!["Task name", "Prompt"],
        current: 1,
        values: vec!["my-task".to_string()],
        input,
    });
    let text = render_text(&mut app, 80, 24);
    assert!(text.contains("abc█d"), "caret not mid-line: {text:?}");
}

#[test]
fn form_popup_long_prompt_keeps_cursor_visible() {
    use super::super::app::FormKind;

    let fields = vec!["Task name", "Prompt"];
    let mut input = String::new();
    for i in 0..40 {
        input.push_str(&format!("word{i} "));
    }
    input.push_str("ZZZTAILZZZ");

    let form = Form {
        kind: FormKind::AddTask,
        title: "Add task to catalog",
        fields,
        current: 1,
        values: vec!["my-task".to_string()],
        input: TextBuffer::new(input),
    };

    let mut app = App::new();
    app.popup = Popup::Form(form);
    let text = render_text(&mut app, 80, 24);
    assert!(text.contains('█'), "cursor missing: {text:?}");
    assert!(text.contains("ZZZTAILZZZ"), "tail clipped: {text:?}");
    assert!(text.contains("Enter: next"), "footer not docked: {text:?}");

    let theme = app.theme;
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    let mut rect = Rect::new(0, 0, 0, 0);
    if let Popup::Form(form) = &app.popup {
        terminal.draw(|f| rect = draw_form(f, form, theme)).unwrap();
    } else {
        panic!("expected form popup");
    }
    assert!(rect.y + rect.height <= 24, "form overflows frame: {rect:?}");
    assert!(rect.x + rect.width <= 80, "form overflows frame: {rect:?}");
}

#[test]
fn scrolling_body_layout_clamps_scroll() {
    let (rect, scroll) = scrolling_body_layout(Rect::new(0, 0, 80, 24), 70, 40, 2, 39);
    assert!(rect.height <= 20, "popup exceeds frame: {rect:?}");
    let viewport = rect.height.saturating_sub(2).saturating_sub(2);
    assert!(viewport > 0);
    assert!(scroll + viewport > 39);
    assert!(scroll <= 40 - viewport);
}

fn usage_stats_for(period: UsagePeriod) -> favetto_core::model::UsageStats {
    use favetto_core::model::{AgentUsage, UsageBucket, UsageStats, UsageTotals};

    let start = Timestamp::from_unix_timestamp_millis(1_700_000_000_000).unwrap();
    let bucket = |offset: i64, input: u64, cost: Option<f64>| UsageBucket {
        start: start + time::Duration::hours(offset),
        end: start + time::Duration::hours(offset + 1),
        usage: AgentUsage {
            input_tokens: input,
            output_tokens: input / 2,
            cost_usd: cost,
            ..Default::default()
        },
        runs: 1,
    };
    UsageStats {
        period,
        totals: UsageTotals {
            usage: AgentUsage {
                input_tokens: 1500,
                output_tokens: 250,
                cost_usd: Some(0.5),
                ..Default::default()
            },
            runs: 2,
        },
        buckets: vec![bucket(0, 1000, Some(0.25)), bucket(1, 500, Some(0.25))],
    }
}

#[test]
fn usage_tab_renders_totals_and_charts_for_every_period() {
    for period in UsagePeriod::ALL {
        let mut app = App::new();
        app.tab = Tab::Usage;
        app.usage_period = period;
        app.usage_stats = Some(usage_stats_for(period));
        let text = render_text(&mut app, 110, 30);
        assert!(text.contains("Usage"), "{period:?}: {text:?}");
        assert!(text.contains(period.label()), "{period:?}: {text:?}");
        assert!(text.contains("Runs: 2"), "{period:?}: {text:?}");
        assert!(text.contains("Tokens:"), "{period:?}: {text:?}");
        assert!(text.contains("(in 1.5k · out 250)"), "{period:?}: {text:?}");
        assert!(text.contains("$0.5000"), "{period:?}: {text:?}");
        assert!(text.contains("Tokens "), "{period:?}: {text:?}");
        assert!(text.contains("Cost (USD)"), "{period:?}: {text:?}");
    }
}

#[test]
fn usage_tab_labels_each_bucket_by_period() {
    // Year labels are month abbreviations; day labels are hours.
    let mut app = App::new();
    app.tab = Tab::Usage;
    app.usage_period = UsagePeriod::Year;
    app.usage_stats = Some(usage_stats_for(UsagePeriod::Year));
    let text = render_text(&mut app, 110, 30);
    assert!(text.contains("Nov"), "year bucket label missing: {text:?}");

    app.usage_period = UsagePeriod::Day;
    app.usage_stats = Some(usage_stats_for(UsagePeriod::Day));
    let text = render_text(&mut app, 110, 30);
    assert!(text.contains(" per hour"), "day unit missing: {text:?}");
}

#[test]
fn usage_tab_shows_loading_then_fetch_error() {
    let mut app = App::new();
    app.tab = Tab::Usage;
    let text = render_text(&mut app, 100, 20);
    assert!(text.contains("Loading usage"), "{text:?}");

    app.set_usage_error("usage.stats failed: boom".to_string());
    let text = render_text(&mut app, 100, 20);
    assert!(text.contains("boom"), "{text:?}");
}

#[test]
fn usage_formatting_helpers_are_compact_and_guarded() {
    assert_eq!(short_tokens(0), "0");
    assert_eq!(short_tokens(999), "999");
    assert_eq!(short_tokens(1_234), "1.2k");
    assert_eq!(short_tokens(2_500_000), "2.5M");

    // Unknown cost is not the same as a reported zero.
    let zero = AgentCost::usd(0.0);
    let reported = AgentCost::usd(0.0312);
    let estimated = AgentCost::estimated(0.0123, AgentCost::USD);
    assert_eq!(format_cost(None), "—");
    assert_eq!(format_cost(Some(&zero)), "$0.0000");
    assert_eq!(format_cost(Some(&reported)), "$0.0312");
    assert_eq!(format_cost(Some(&estimated)), "~$0.0123");
    assert_eq!(cost_bar_value(None), 0);
    assert_eq!(cost_bar_value(Some(&reported)), 31_200);
    assert_eq!(cost_bar_value(Some(&AgentCost::new(2.0, "credits"))), 0);

    let start = Timestamp::from_unix_timestamp_millis(1_700_000_000_000).unwrap();
    assert_eq!(bucket_label(UsagePeriod::Year, start).len(), 3);
    assert_eq!(bucket_label(UsagePeriod::Day, start).len(), 2);
}

#[test]
fn status_bar_shows_the_active_repo_badge() {
    let mut app = App::with_theme(Theme::dark());
    app.set_repos(
        vec![favetto_core::model::RepoInfo {
            name: "favetto".to_string(),
            path: "/code/favetto".to_string(),
            available: true,
            active: true,
            source: favetto_core::model::RepoSource::Manual,
        }],
        Some("favetto".to_string()),
    );
    let text = render_text(&mut app, 120, 24);
    assert!(text.contains("repo: favetto"), "{text:?}");

    // With no active repo the badge reads `global`.
    app.set_repos(Vec::new(), None);
    let text = render_text(&mut app, 120, 24);
    assert!(text.contains("repo: global"), "{text:?}");
}

#[test]
fn tasks_table_shows_repo_column_and_labels_global() {
    let mut app = App::new();
    app.tab = Tab::Tasks;
    app.tasks = vec![geom_task("repo:my-repo/triage"), geom_task("bare")];

    let text = render_text(&mut app, 220, 24);
    assert!(text.contains("REPO"), "repo header missing: {text:?}");
    assert!(text.contains("my-repo"), "repo name missing: {text:?}");
    assert!(text.contains("global"), "global label missing: {text:?}");
}

#[test]
fn tasks_table_renders_the_kind_column() {
    let mut app = App::new();
    app.tab = Tab::Tasks;
    app.tasks = vec![geom_task("agent_run"), geom_task("action_run")];

    let mut agent = catalog_entry("agent_run");
    agent.schedule = Some("0 9 * * *".to_string());
    let mut action = catalog_entry("action_run");
    action.kind = "action".to_string();
    app.set_catalog(vec![agent, action]);

    let text = render_text(&mut app, 220, 24);
    assert!(text.contains("KIND"), "kind header missing: {text:?}");
    assert!(
        text.contains("scheduled"),
        "scheduled label missing: {text:?}"
    );
    assert!(text.contains("action"), "action label missing: {text:?}");
}

#[test]
fn tasks_table_filters_to_the_active_repo() {
    let mut app = App::new();
    app.tab = Tab::Tasks;
    app.tasks = vec![geom_task("repo:my-repo/triage"), geom_task("other_task")];
    app.active_repo = Some("my-repo".to_string());

    let text = render_text(&mut app, 220, 24);
    assert!(text.contains("triage"), "bare task name missing: {text:?}");
    assert!(
        !text.contains("repo:my-repo/triage"),
        "storage identity must not leak into the task column: {text:?}"
    );
    assert!(
        text.contains("my-repo"),
        "repo column must still show the namespace: {text:?}"
    );
    assert!(
        !text.contains("other_task"),
        "foreign task must be filtered: {text:?}"
    );
    assert_eq!(app.tasks_geom.len, 1, "geometry tracks the visible rows");
}

#[test]
fn events_list_shows_repo_column_and_filters_to_the_active_repo() {
    use favetto_core::model::{Event, EventKind};

    let mut app = App::new();
    app.tab = Tab::Events;
    app.ingest_event(Event {
        id: 1,
        kind: EventKind::TaskStarted,
        payload: serde_json::json!({ "name": "repo:my-repo/build" }),
        created_at: Timestamp::now(),
    });
    app.ingest_event(Event {
        id: 2,
        kind: EventKind::TaskStarted,
        payload: serde_json::json!({ "name": "global_task" }),
        created_at: Timestamp::now(),
    });

    let text = render_text(&mut app, 120, 30);
    assert!(text.contains("REPO"), "repo header missing: {text:?}");
    assert!(text.contains("my-repo"), "repo label missing: {text:?}");
    assert!(
        text.contains("Events (2)"),
        "global count missing: {text:?}"
    );

    app.active_repo = Some("my-repo".to_string());
    let text = render_text(&mut app, 120, 30);
    assert!(
        text.contains("Events (1)"),
        "filtered count missing: {text:?}"
    );
    assert!(
        !text.contains("global_task"),
        "foreign event must be filtered: {text:?}"
    );
    assert_eq!(app.events_geom.len, 1, "geometry tracks the visible rows");
}

#[test]
fn agent_selection_highlights_cells() {
    let mut app = App::new();
    app.tab = Tab::Agent;
    app.agent_session_id = Some("s1".into());
    app.agent_name = Some("demo".into());
    app.agent_running = true;
    app.term.process(b"hello agent");
    app.agent_selection = Some(AgentSelection {
        anchor: (0, 1),
        cursor: (0, 4),
        moved: true,
    });

    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| draw(f, &mut app)).unwrap();

    let area = app.agent_area.expect("agent area recorded during draw");
    let buffer = terminal.backend().buffer();
    let selected = buffer.cell((area.x + 2, area.y)).unwrap();
    assert!(
        selected.modifier.contains(Modifier::REVERSED),
        "selected cell not reversed"
    );
    let unselected = buffer.cell((area.x, area.y)).unwrap();
    assert!(
        !unselected.modifier.contains(Modifier::REVERSED),
        "unselected cell must not be reversed"
    );
}

#[test]
fn status_bar_shows_copy_notice() {
    let mut app = App::new();
    app.copy_notice = Some("copied 5 chars".to_string());
    let text = render_text(&mut app, 200, 24);
    assert!(text.contains("copied 5 chars"), "{text:?}");
}
