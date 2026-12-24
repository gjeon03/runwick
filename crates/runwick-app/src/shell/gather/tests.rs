use super::*;
use crate::state::layout::Direction;
use crate::state::{PanelTarget, RightPanel, UiState};
use crate::views::assistant::tests::conversation;
use egui::{Event, PointerButton};
use runwick_core::api::projects::{Project, ProjectKind, ProjectsList, Workspace, WorkspaceQuery, WorkspacesList};
use runwick_core::api::sessions::{SessionQuery, SessionsList};
use uuid::Uuid;

const HOST: HostKey = HostKey::Local;

/// Two projects, `쇼핑몰` and `블로그`, each with one workspace and one session.
struct Fixture {
    ctx: egui::Context,
    app: App,
    ws: [WsKey; 2],
    projects: [ProjectId; 2],
    sessions: Vec<SessionInfo>,
}

impl Fixture {
    fn new() -> Self {
        let ctx = egui::Context::default();
        ctx.set_os(egui::os::OperatingSystem::Mac);
        crate::theme::install_fonts(&ctx);
        let mut app = App::offline(&ctx);
        let now = runwick_core::now();
        let ids = [Uuid::new_v4(), Uuid::new_v4()];
        let spaces = [Uuid::new_v4(), Uuid::new_v4()];
        let project = |i: usize, name: &str| -> Project {
            serde_json::from_value(serde_json::json!({
                "id": ids[i], "name": name, "root": "/tmp/p", "is_git": false, "favorite": false, "archived": false,
                "created_at": now, "last_opened_at": null, "kind": ProjectKind::Normal,
            }))
            .unwrap()
        };
        let space = |i: usize| -> Workspace {
            serde_json::from_value(serde_json::json!({
                "id": spaces[i], "project_id": ids[i], "name": "기본 공간", "path": "/tmp/p", "kind": "default",
                "archived": false, "created_at": now, "last_used_at": null,
            }))
            .unwrap()
        };
        app.hub.seed::<ProjectsList>(HOST, &(), vec![project(0, "쇼핑몰"), project(1, "블로그")]);
        app.hub.seed::<WorkspacesList>(HOST, &WorkspaceQuery::default(), vec![space(0), space(1)]);
        crate::views::assistant::tests::seed(&mut app, vec![]);
        let ws = spaces.map(|id| WsKey { host: HOST, id });
        app.ui.page = Page::Work;
        app.ui.selected_ws = Some(ws[0]);
        app.ui.selected_project = Some(ids[0]);
        let mut f = Self { ctx, app, ws, projects: ids, sessions: vec![] };
        f.session(0, "로그인", Tool::Claude);
        f.session(1, "글쓰기", Tool::Codex);
        f
    }

    fn session(&mut self, project: usize, title: &str, tool: Tool) -> SessionId {
        let mut s = conversation(tool, 5, None);
        s.session.title = title.into();
        (s.session.project_id, s.session.workspace_id) = (self.projects[project], self.ws[project].id);
        let id = s.session.id;
        self.sessions.push(s);
        self.seed();
        id
    }

    fn seed(&mut self) {
        let all = SessionQuery { include_hidden: true, ..Default::default() };
        self.app.hub.seed::<SessionsList>(HOST, &all, self.sessions.clone());
        for ws in self.ws {
            let q = SessionQuery { workspace_id: Some(ws.id), include_hidden: true, ..Default::default() };
            let list = self.sessions.iter().filter(|s| s.session.workspace_id == ws.id).cloned().collect();
            self.app.hub.seed::<SessionsList>(HOST, &q, list);
        }
    }

    fn id(&self, i: usize) -> SessionId {
        self.sessions[i].session.id
    }

    /// 모아 보기 on screen with both sessions; the second is focused.
    fn gathered() -> Self {
        let mut f = Self::new();
        open(&mut f.app);
        let (a, b) = (f.id(0), f.id(1));
        add(&mut f.app, HOST, a);
        add(&mut f.app, HOST, b);
        follow(&mut f.app);
        f
    }

    fn tabs(&self, set: WsKey) -> Vec<TabKind> {
        self.app.ui.tabset(&set).map(|s| s.tabs.iter().map(|t| t.kind.clone()).collect()).unwrap_or_default()
    }

    /// Draws the center and returns the texts on it.
    fn frame(&mut self, events: Vec<Event>) -> Vec<(String, Pos2)> {
        let app = &mut self.app;
        let screen_rect = Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1400.0, 900.0)));
        let ctx = self.ctx.clone();
        let mut out = self.ctx.run_ui(egui::RawInput { screen_rect, events, ..Default::default() }, |ui| {
            crate::shell::center::prepare_panes(app, &ctx);
            follow(app);
            app.ui.sync_panel();
            if let Some(panel) = app.ui.right {
                crate::shell::right::show_docked(app, ui, &panel);
            }
            crate::shell::center::show(app, ui);
            modal::show_container(app, &ctx);
        });
        out.textures_delta.clear();
        let mut texts = Vec::new();
        out.shapes.iter().for_each(|s| collect(&s.shape, &mut texts));
        texts
    }

    fn click(&mut self, text: &str) {
        let texts = self.frame(vec![]);
        let (_, pos) = texts.iter().find(|(t, _)| t == text).unwrap_or_else(|| panic!("no {text} in {texts:?}"));
        let pos = *pos;
        let button =
            |pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        self.frame(vec![Event::PointerMoved(pos)]);
        self.frame(vec![button(true)]);
        self.frame(vec![button(false)]);
    }
}

fn collect(shape: &egui::Shape, out: &mut Vec<(String, Pos2)>) {
    match shape {
        egui::Shape::Text(t) => out.push((t.galley.text().into(), t.pos + t.galley.size() / 2.0)),
        egui::Shape::Vec(v) => v.iter().for_each(|s| collect(s, out)),
        _ => {}
    }
}

fn names(texts: &[(String, Pos2)]) -> Vec<&str> {
    texts.iter().map(|(t, _)| t.as_str()).collect()
}

#[test]
fn sessions_of_two_projects_are_tabs_of_one_screen_named_after_their_project() {
    let mut f = Fixture::gathered();
    let texts = f.frame(vec![]);
    let texts = names(&texts);
    assert!(texts.contains(&"쇼핑몰 · 로그인") && texts.contains(&"블로그 · 글쓰기"), "{texts:?}");
    assert!(f.tabs(f.ws[0]).is_empty() && f.tabs(f.ws[1]).is_empty(), "the projects' own tabs are untouched");
}

#[test]
fn the_selected_workspace_follows_the_pane_but_the_panel_stays() {
    let mut f = Fixture::gathered();
    assert_eq!((f.app.ui.selected_ws, f.app.ui.selected_project), (Some(f.ws[1]), Some(f.projects[1])));
    f.app.ui.sync_panel();
    let target = |session| Some(PanelTarget { host: HOST, session });
    f.app.ui.show_panel_root(RightPanel::Pins, target(f.id(1)));
    let first = f.app.ui.tabset(&SET).unwrap().tabs[0].id;
    f.app.ui.tabset_mut(&SET).select_tab(first);
    follow(&mut f.app);
    f.app.ui.sync_panel();
    assert_eq!((f.app.ui.selected_ws, f.app.ui.selected_project), (Some(f.ws[0]), Some(f.projects[0])));
    assert_eq!((f.app.ui.right, f.app.ui.panel_target()), (Some(RightPanel::Pins), target(f.id(0))));
}

#[test]
fn splitting_here_shows_both_and_leaves_the_project_alone() {
    let mut f = Fixture::gathered();
    let kind = terminal(HOST, f.id(0));
    f.app.ui.open_tab(f.ws[0], kind);
    let project = f.app.ui.tabset(&f.ws[0]).cloned();
    f.frame(vec![]);
    let first = f.app.ui.tabset(&SET).unwrap().tabs[0].id;
    panes::open_tab(&mut f.app, SET, first, Direction::Right);
    assert_eq!(f.app.ui.tabset(&SET).unwrap().pane_count(), 2);
    panes::perform(&mut f.app, panes::Command::Cycle(false));
    follow(&mut f.app);
    assert_eq!(f.app.ui.selected_ws, Some(f.ws[1]), "the command reached the panes on screen");
    assert_eq!(f.app.ui.tabset(&f.ws[0]).cloned(), project);
}

#[test]
fn closing_a_tab_here_only_takes_it_out() {
    let mut f = Fixture::gathered();
    // A shell at its prompt would stop, and one with a command would ask, in its project.
    let shell = f.session(0, "셸", Tool::Shell);
    let live = serde_json::json!({
        "id": shell, "phase": "running", "busy": false, "attention": null, "last_output_at": null, "cols": 80,
        "rows": 24, "pid": 1, "input_owner": null, "unread": false, "foreground_job": true,
    });
    f.sessions.last_mut().unwrap().live = Some(serde_json::from_value(live).unwrap());
    f.seed();
    let own = f.app.ui.open_tab(f.ws[0], terminal(HOST, shell));
    add(&mut f.app, HOST, shell);
    let id = f.app.ui.focused_tab().unwrap().id;
    actions::close_tab(&mut f.app, SET, id);
    assert!(f.app.shell.modal.close_shell.is_none(), "nothing is asked");
    assert!(!has(&f.app, HOST, shell));
    assert!(f.app.ui.tabset(&f.ws[0]).unwrap().tabs.iter().any(|t| t.id == own), "still a tab of its project");
}

#[test]
fn going_to_a_project_leaves_and_opening_a_session_that_is_here_stays() {
    let mut f = Fixture::gathered();
    let (a, c) = (f.id(0), f.session(0, "결제", Tool::Claude));
    actions::open_session(&mut f.app, f.projects[0], f.ws[0], a, false);
    assert!(f.app.ui.gathering);
    assert_eq!(f.app.ui.focused_session(), Some((HOST, a)));
    assert!(f.tabs(f.ws[0]).is_empty());
    actions::open_session(&mut f.app, f.projects[0], f.ws[0], c, false);
    assert!(!f.app.ui.gathering, "a session that is not here opens in its project");
    assert_eq!(f.app.ui.focused_session(), Some((HOST, c)));
    open(&mut f.app);
    follow(&mut f.app);
    assert_eq!(f.app.ui.focused_session(), Some((HOST, a)), "모아 보기 is as it was left");
    actions::select_workspace(&mut f.app, f.projects[0], f.ws[0]);
    assert!(!f.app.ui.gathering, "the workspace that was already followed can be opened too");
}

#[test]
fn a_session_started_here_is_a_tab_here_and_in_its_project() {
    let mut f = Fixture::gathered();
    let kind = terminal(HOST, f.id(1));
    f.app.ui.open_tab(f.ws[1], kind.clone());
    let new = Uuid::new_v4();
    started(&mut f.app, f.ws[1], new, None);
    assert!(f.app.ui.gathering);
    assert_eq!(f.app.ui.focused_session(), Some((HOST, new)));
    assert_eq!(f.tabs(f.ws[1]), [kind, terminal(HOST, new)]);
    sync(&mut f.app);
    assert!(has(&f.app, HOST, new), "the list does not have it yet");
}

#[test]
fn a_handed_over_conversation_stays_here() {
    let mut f = Fixture::gathered();
    let from = f.id(1);
    let new = f.session(1, "이어서", Tool::Codex);
    let info = f.sessions.last().unwrap().clone();
    actions::handed_off(&mut f.app, HOST, from, info);
    assert!(f.app.ui.gathering);
    assert_eq!(f.app.ui.focused_session(), Some((HOST, new)));
}

#[test]
fn gone_sessions_leave_and_a_device_that_is_away_keeps_its_tabs() {
    let mut f = Fixture::gathered();
    let (away, remote) = (HostKey::Device(Uuid::new_v4()), Uuid::new_v4());
    add(&mut f.app, away, remote);
    let first = f.id(0);
    f.sessions.remove(0);
    f.seed();
    sync(&mut f.app);
    assert!(!has(&f.app, HOST, first));
    assert!(has(&f.app, HOST, f.id(0)) && has(&f.app, away, remote));
}

#[test]
fn it_is_saved_and_survives_the_check_of_workspaces() {
    let mut f = Fixture::gathered();
    let saved = serde_json::to_value(&f.app.ui).unwrap();
    f.app.ui = serde_json::from_value::<UiState>(saved).unwrap();
    assert!(f.app.ui.gathering);
    f.app.shell.layout = crate::shell::layout::State::new(true);
    crate::shell::layout::validate(&mut f.app);
    assert_eq!(f.tabs(SET).len(), 2);
    let mut old = serde_json::to_value(UiState::default()).unwrap();
    old.as_object_mut().unwrap().remove("gathering");
    assert!(!serde_json::from_value::<UiState>(old).unwrap().gathering, "a layout from before");
}

#[test]
fn files_opened_here_open_here_and_count_as_unsaved_work_of_their_folder() {
    let mut f = Fixture::gathered();
    crate::views::docs::open(&mut f.app, f.ws[1], "README.md", false);
    let doc = TabKind::Doc { ws: f.ws[1], path: "README.md".into() };
    assert!(f.tabs(SET).contains(&doc) && f.tabs(f.ws[1]).is_empty());
    assert_eq!(crate::views::split::merge::open_docs(&f.app, f.ws[1]), ["README.md"]);
    assert!(crate::views::split::merge::open_docs(&f.app, f.ws[0]).is_empty());
}

#[test]
fn the_tab_counts_the_workers_of_its_session() {
    let mut f = Fixture::gathered();
    let parent = f.id(0);
    f.session(0, "작업자", Tool::Claude);
    f.sessions.last_mut().unwrap().session.parent_id = Some(parent);
    f.seed();
    let sessions = session_map(&mut f.app);
    let set = f.app.ui.tabset(&SET).unwrap().clone();
    let counts: Vec<_> = (set.tabs.iter())
        .map(|t| {
            let mut look = tabs::look(&f.app, t, &sessions);
            label(&mut f.app, t, &mut look);
            look.workers
        })
        .collect();
    assert_eq!(counts, [1, 0]);
}

#[test]
fn the_dialog_lists_every_project_and_adds_one_after_another() {
    let mut f = Fixture::new();
    f.session(0, "결제", Tool::Claude);
    open(&mut f.app);
    f.click("세션 고르기");
    f.click("로그인");
    assert_eq!(f.app.ui.modal, Some(Modal::Gather), "it stays open for the next one");
    f.click("글쓰기");
    assert_eq!(f.tabs(SET), [terminal(HOST, f.id(0)), terminal(HOST, f.id(1))]);
    let rows = |f: &mut Fixture| choices(&mut f.app).into_iter().map(|c| (c.title, c.inside)).collect::<Vec<_>>();
    let row = |title: &str, inside| (title.to_string(), inside);
    let before = rows(&mut f);
    f.click("로그인");
    assert_eq!(f.tabs(SET), [terminal(HOST, f.id(1))], "again takes it out");
    f.sessions[1].session.last_active_at = Some(runwick_core::now() + chrono::Duration::minutes(5));
    f.seed();
    let after = rows(&mut f);
    assert_eq!(before.iter().map(|r| &r.0).collect::<Vec<_>>(), after.iter().map(|r| &r.0).collect::<Vec<_>>());
    f.app.shell.gather.search = "블로그".into();
    assert_eq!(rows(&mut f), [row("글쓰기", true)]);
    f.app.shell.gather.search = "쇼핑".into();
    assert_eq!(rows(&mut f).len(), 2);
    f.app.shell.gather.target = Some(panes::Target::Replace(1));
    f.app.shell.gather.search = "블로그".into();
    assert!(rows(&mut f).is_empty(), "for a pane only sessions that are not a tab here yet");
    f.app.shell.gather.target = None;
    f.click("완료");
    assert_eq!(f.app.ui.modal, None);
}

#[test]
fn adding_from_a_project_changes_nothing_on_screen() {
    let mut f = Fixture::new();
    let a = f.id(0);
    toggle(&mut f.app, HOST, a);
    assert!(has(&f.app, HOST, a) && !f.app.ui.gathering);
    assert_eq!(f.app.ui.focused_session(), None);
    toggle(&mut f.app, HOST, a);
    assert!(!has(&f.app, HOST, a));
}

#[test]
fn a_long_project_name_leaves_room_for_the_title() {
    assert_eq!(short("쇼핑몰"), "쇼핑몰");
    assert_eq!(short("아주아주긴프로젝트이름입니다"), "아주아주긴프로젝트이름…");
}

#[test]
fn a_folder_opened_just_now_stays_selected_until_the_lists_have_it() {
    let mut f = Fixture::new();
    crate::shell::layout::tests::mark_restored(&mut f.app);
    let (project, ws) = (Uuid::new_v4(), WsKey { host: HOST, id: Uuid::new_v4() });
    actions::select_workspace(&mut f.app, project, ws);
    crate::shell::layout::validate(&mut f.app);
    assert_ne!(f.app.ui.selected_ws, Some(ws), "a hidden space is not waited for");
    actions::select_new_workspace(&mut f.app, project, ws);
    crate::shell::layout::validate(&mut f.app);
    assert_eq!((f.app.ui.selected_ws, f.app.ui.selected_project), (Some(ws), Some(project)));
    assert!(f.app.ui.expanded_projects.contains(&project));
    crate::shell::layout::tests::age_selection(&mut f.app);
    crate::shell::layout::validate(&mut f.app);
    assert_ne!(f.app.ui.selected_ws, Some(ws), "one that never comes is given up");
}

#[test]
fn replacing_what_a_pane_shows_uses_the_project_of_that_pane() {
    let mut f = Fixture::gathered();
    let first = f.app.ui.tabset(&SET).unwrap().tabs[0].id;
    f.frame(vec![]);
    panes::open_tab(&mut f.app, SET, first, Direction::Right);
    f.frame(vec![]);
    assert_eq!(f.app.ui.selected_ws, Some(f.ws[0]), "the right pane is focused");
    f.click("바꾸기");
    f.frame(vec![]);
    assert_eq!(f.app.ui.selected_ws, Some(f.ws[1]), "the left one was pressed");
}

#[test]
fn a_project_opened_when_none_was_selected_leaves_too() {
    let mut f = Fixture::new();
    open(&mut f.app);
    f.app.ui.selected_ws = None;
    actions::select_workspace(&mut f.app, f.projects[0], f.ws[0]);
    assert!(!f.app.ui.gathering);
}

#[test]
fn tabs_of_a_hidden_project_leave_as_its_own_tabs_do() {
    let mut f = Fixture::gathered();
    crate::views::docs::open(&mut f.app, f.ws[1], "README.md", false);
    let fresh = Uuid::new_v4();
    started(&mut f.app, f.ws[1], fresh, None);
    let mut projects = (*data::projects(&mut f.app).data.unwrap()).clone();
    projects[1].archived = true;
    f.app.hub.seed::<ProjectsList>(HOST, &(), projects);
    sync(&mut f.app);
    assert_eq!(f.tabs(SET), [terminal(HOST, f.id(0)), terminal(HOST, fresh)]);
}

#[test]
fn a_timeline_belongs_to_its_project() {
    let mut f = Fixture::gathered();
    let project = Some(f.projects[0]);
    f.app.ui.open_tab(SET, TabKind::Timeline { project });
    follow(&mut f.app);
    assert_eq!((f.app.ui.selected_ws, f.app.ui.selected_project), (Some(f.ws[0]), project));
    let texts = f.frame(vec![]);
    assert!(names(&texts).iter().any(|t| t.starts_with("쇼핑몰 · ") && *t != "쇼핑몰 · 로그인"), "{texts:?}");
}

#[test]
fn a_file_open_here_and_in_its_project_is_one_unsaved_file() {
    let mut f = Fixture::gathered();
    let doc = TabKind::Doc { ws: f.ws[1], path: "README.md".into() };
    f.app.ui.open_tab(f.ws[1], doc.clone());
    f.app.ui.open_tab(SET, doc);
    assert_eq!(f.app.ui.open_files(), [(f.ws[1], "README.md".to_string())].into());
}

fn note(project: ProjectId, title: &str, position: i64) -> runwick_core::api::notes::Note {
    let now = runwick_core::now();
    runwick_core::api::notes::Note {
        id: Uuid::new_v4(),
        project_id: Some(project),
        title: title.into(),
        body: String::new(),
        position,
        created_at: now,
        updated_at: now,
    }
}

#[test]
fn the_tab_bar_menu_opens_a_note_of_the_project_as_a_tab() {
    let mut f = Fixture::new();
    let (late, early) = (note(f.projects[0], "회의", 2), note(f.projects[0], "할 일", 1));
    let id = late.id;
    crate::views::notes::seed_list(&mut f.app, f.projects[0], vec![late, early]);
    crate::views::notes::seed_list(&mut f.app, f.projects[1], vec![note(f.projects[1], "초고", 1)]);
    let kind = terminal(HOST, f.id(0));
    f.app.ui.open_tab(f.ws[0], kind.clone());
    f.click(crate::icons::CHEVRON_DOWN);
    let texts = f.frame(vec![]);
    let texts = names(&texts);
    let at = |label: &str| texts.iter().position(|t| *t == label).unwrap_or_else(|| panic!("no {label} in {texts:?}"));
    assert!(at("새 CLI  ⌘T") < at("새 노트") && at("새 노트") < at("할 일") && at("할 일") < at("회의"));
    assert!(!texts.contains(&"초고"), "notes of another project stay out");
    f.click("회의");
    assert_eq!(f.tabs(f.ws[0]), [kind, TabKind::Note { id }]);
    let texts = f.frame(vec![]);
    assert!(!names(&texts).contains(&"새 CLI  ⌘T"), "the menu closed");
}

#[test]
fn the_tab_bar_menu_starts_a_cli_and_says_when_there_is_no_note() {
    let mut f = Fixture::new();
    crate::views::notes::seed_list(&mut f.app, f.projects[0], vec![]);
    let kind = terminal(HOST, f.id(0));
    f.app.ui.open_tab(f.ws[0], kind);
    f.click(crate::icons::CHEVRON_DOWN);
    let texts = f.frame(vec![]);
    assert!(names(&texts).contains(&"아직 노트가 없어요"), "{texts:?}");
    let (_, arrow) = texts.iter().find(|(t, _)| t == crate::icons::CHEVRON_DOWN).unwrap();
    let (_, first) = texts.iter().find(|(t, _)| t == "새 CLI  ⌘T").unwrap();
    assert!(arrow.x - first.x < 260.0, "the menu is as narrow as the others: {} {}", arrow.x, first.x);
    f.click("새 CLI  ⌘T");
    assert!(matches!(f.app.ui.modal, Some(Modal::NewSession { ws }) if ws == f.ws[0]));
}

#[test]
fn the_tab_bar_menu_here_offers_sessions_and_notes_of_the_focused_project() {
    let mut f = Fixture::gathered();
    let n = note(f.projects[1], "초고", 1);
    let id = n.id;
    crate::views::notes::seed_list(&mut f.app, f.projects[0], vec![note(f.projects[0], "회의", 1)]);
    crate::views::notes::seed_list(&mut f.app, f.projects[1], vec![n]);
    f.click(crate::icons::CHEVRON_DOWN);
    let texts = f.frame(vec![]);
    let texts = names(&texts);
    assert!(texts.contains(&"세션 고르기…") && texts.contains(&"새 CLI  ⌘T") && !texts.contains(&"회의"), "{texts:?}");
    f.click("초고");
    assert!(f.tabs(SET).contains(&TabKind::Note { id }), "it opened here");
    assert!(f.tabs(f.ws[1]).is_empty(), "and not in its project");
}

#[test]
fn a_long_note_title_does_not_widen_the_menu() {
    let mut f = Fixture::new();
    let title = "아주 긴 제목 ".repeat(20);
    crate::views::notes::seed_list(&mut f.app, f.projects[0], vec![note(f.projects[0], &title, 1)]);
    let kind = terminal(HOST, f.id(0));
    f.app.ui.open_tab(f.ws[0], kind);
    f.click(crate::icons::CHEVRON_DOWN);
    f.frame(vec![]);
    let texts = f.frame(vec![]);
    // Texts are returned with their centers: an uncut title would be centered far from the row start.
    let (_, new) = texts.iter().find(|(t, _)| t == "새 노트").unwrap();
    let (_, long) = texts.iter().find(|(t, _)| t.starts_with("아주 긴 제목")).unwrap();
    assert!(long.x - new.x < 150.0, "{} {}", long.x, new.x);
}

#[test]
fn a_press_that_takes_no_keyboard_leaves_it_with_the_pane_that_had_it() {
    let mut f = Fixture::gathered();
    let first = f.app.ui.tabset(&SET).unwrap().tabs[0].id;
    panes::open_tab(&mut f.app, SET, first, Direction::Right);
    for s in &mut f.sessions {
        let live = serde_json::json!({
            "id": s.session.id, "phase": "running", "busy": false, "attention": null, "last_output_at": null,
            "cols": 80, "rows": 24, "pid": 1, "input_owner": null, "unread": false,
        });
        s.live = Some(serde_json::from_value(live).unwrap());
    }
    f.seed();
    f.app.ui.sync_panel();
    f.app.ui.show_panel_root(RightPanel::Workers, None);
    let right = Some((HOST, f.id(0)));
    f.frame(vec![]);
    f.frame(vec![]);
    assert_eq!((f.app.ui.focused_session(), crate::terminal::focused_session(&f.app)), (right, right));
    // The pane at the left was never used. A press on plain text of the panel takes the keyboard from
    // the terminal for a moment, as a button does.
    f.click("작업자 0");
    f.frame(vec![]);
    f.frame(vec![]);
    assert_eq!((f.app.ui.focused_session(), crate::terminal::focused_session(&f.app)), (right, right));
}
