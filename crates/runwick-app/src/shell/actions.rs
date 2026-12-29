//! Navigation and host mutations shared by the shell's surfaces (sidebar, tabs, palette,
//! shortcuts). Feature views may call these too (for example to open a session's tab).

use crate::App;
use crate::client::HostKey;
use crate::state::{Modal, Page, RightPanel, TabId, TabKind, WsKey};
use runwick_core::api::projects::{
    OpenFolder, Opened, ProjectId, ProjectUpdate, ProjectsOpen, ProjectsUpdate, WorkspaceUpdate, WorkspacesUpdate,
};
use runwick_core::api::sessions::{
    AfterStop, CloseIdleShell, CloseShellResult, ExpectedRun, HandoffSession, Phase, Restart, RestartObserved,
    RunIdentity, SessionId, SessionInfo, SessionLive, SessionUpdate, SessionsCloseIdleShell, SessionsHandoff,
    SessionsRestartObserved, SessionsStart, SessionsStopObserved, SessionsUpdate, StartSession, Stop, StopObserved,
    Tool,
};
use runwick_core::josa;
use runwick_core::rpc::{RpcError, codes};

pub const HANDOFF_LABEL: &str = "이전 대화 넘겨 새로 시작";
pub const HANDOFF_TIP: &str =
    "새 대화를 만들고 이 세션의 처음 요청·핀·최근 대화를 첫 메시지로 넘겨요. 같은 대화를 이어가는 것은 아니에요.";

pub fn handoff_session(app: &mut App, host: HostKey, id: SessionId) {
    let (cols, rows) = app.shell.center.terminal_grid();
    app.hub.call::<SessionsHandoff>(host, HandoffSession { id, cols, rows }, move |app, res| match res {
        Ok(info) => handed_off(app, host, id, info),
        Err(e) => app.toast_error(&format!("이전 대화를 넘기지 못했어요: {}", e.message)),
    });
}

/// Show the session a hand-off of `from` started. The host makes the hand-off of an assistant
/// conversation the assistant too, and the list may not have the new one yet: `from` decides.
pub(crate) fn handed_off(app: &mut App, host: HostKey, from: SessionId, info: SessionInfo) {
    use crate::views::assistant::{self, Waiting};
    match assistant::identify(app, host, info.session.project_id, from) {
        Some(true) => assistant::show_started(app, info),
        Some(false) => {
            let ws = WsKey { host, id: info.session.workspace_id };
            if app.ui.gathering && super::gather::has(app, host, from) {
                super::gather::started(app, ws, info.session.id, None);
                return;
            }
            let project = data_project(app, ws).unwrap_or(info.session.project_id);
            open_session(app, project, ws, info.session.id, false);
        }
        None => app.feat.assistant.waiting = Some(Waiting::HandedOff { host, from, info: Box::new(info) }),
    }
}

fn data_project(app: &mut App, ws: WsKey) -> Option<ProjectId> {
    super::data::workspaces(app).data.and_then(|list| super::data::find_ws(&list, &ws).map(|w| w.project_id))
}

/// Ask for a folder with the system dialog and open it as a project.
pub fn open_folder_dialog(app: &mut App, group: Option<uuid::Uuid>) {
    let picker = rfd::FileDialog::new().set_title("폴더 열기").set_can_create_directories(true);
    if let Some(dir) = picker.pick_folder() {
        open_folder(app, dir.to_string_lossy().to_string(), group);
    }
}

/// Open a folder as a project (or move to it when already known) and select its workspace.
/// With a `group` the project goes there, also one that was already open.
pub fn open_folder(app: &mut App, path: String, group: Option<uuid::Uuid>) {
    app.hub.call::<ProjectsOpen>(HostKey::Local, OpenFolder { path }, move |app, res| match res {
        Ok(o) => {
            opened(app, &o);
            super::sidebar::join_group(app, &o.project, group);
        }
        Err(e) => app.toast_error(&e.message),
    });
}

/// After 폴더 열기: show the project, and say so when it was already open.
pub fn opened(app: &mut App, o: &Opened) {
    select_opened(app, o);
    if !o.created {
        app.toast_info(&format!("이미 열려 있는 {} 이동했어요", josa::euro_ro(&o.project.name)));
    }
}

/// Show the workspace a folder was opened as.
pub fn select_opened(app: &mut App, o: &Opened) {
    let ws = WsKey { host: HostKey::Local, id: o.workspace.id };
    if app.ui.page == Page::Welcome {
        app.ui.page = Page::Work;
    }
    select_new_workspace(app, o.project.id, ws);
}

/// Select a workspace made or added just now: the lists may not have it yet.
pub fn select_new_workspace(app: &mut App, project: ProjectId, ws: WsKey) {
    app.shell.layout.note_selected(ws);
    select_workspace(app, project, ws);
}

/// Select a workspace: its tabs and files replace the center (other workspaces keep running).
pub fn select_workspace(app: &mut App, project: ProjectId, ws: WsKey) {
    // Leaving 모아 보기 is no switch between spaces of one project: no notice about it.
    let left = std::mem::take(&mut app.ui.gathering);
    let prev = app.ui.selected_ws.filter(|_| !left);
    let changed = prev != Some(ws);
    app.ui.selected_project = Some(project);
    app.ui.selected_ws = Some(ws);
    app.ui.expanded_projects.insert(project);
    if app.ui.page == Page::Settings {
        app.ui.page = Page::Work;
    }
    if changed {
        crate::views::notes::flush(app, crate::views::notes::model::Flush::WorkspaceChange);
        app.shell.center.note_switch(prev, ws);
        app.shell.sidebar.flyout = false;
        if ws.host == HostKey::Local {
            app.hub.call::<WorkspacesUpdate>(
                ws.host,
                WorkspaceUpdate { id: ws.id, touch: true, ..Default::default() },
                |_, _| {},
            );
        }
    }
}

/// Select a project: expand it and open its most recently used workspace.
pub fn select_project(app: &mut App, project: ProjectId) {
    app.ui.expanded_projects.insert(project);
    let Some(list) = super::data::workspaces(app).data else { return };
    if let Some(w) = super::layout::best_workspace(&list, project) {
        let key = super::data::ws_key(w);
        select_workspace(app, project, key);
    }
}

/// Open (or focus) a session's terminal tab in its workspace. Shows the tab again if it was closed.
/// An assistant conversation opens in the right panel's assistant tab instead; until it is known
/// whether the session is one, the open waits (a later open replaces it). While 모아 보기 is on
/// screen a session that is in it is selected there.
pub fn open_session(app: &mut App, project: ProjectId, ws: WsKey, session: SessionId, hidden: bool) {
    use crate::views::assistant::{self, Waiting};
    app.feat.assistant.waiting = None;
    match assistant::identify(app, ws.host, project, session) {
        Some(false) => {}
        Some(true) => {
            assistant::open(app, Some(session));
            return;
        }
        None => {
            app.feat.assistant.waiting = Some(Waiting::Open { project, ws, session, hidden });
            return;
        }
    }
    if app.ui.gathering && super::gather::has(app, ws.host, session) {
        app.ui.page = Page::Work;
        super::gather::add(app, ws.host, session);
        return;
    }
    select_workspace(app, project, ws);
    app.shell.center.note_opened(session);
    app.ui.open_tab(ws, TabKind::Terminal { host: ws.host, session });
    if hidden {
        let upd = SessionUpdate { id: session, hidden: Some(false), ..Default::default() };
        app.hub.send::<SessionsUpdate>(ws.host, upd);
    }
}

/// Show the archived sessions of a workspace. Nothing is restored: that stays the person's choice.
pub fn show_archived_sessions(app: &mut App, ws: WsKey) {
    super::sidebar::show_archived_sessions(app, ws);
}

/// Open a document-like tab (timeline, history) in the selected workspace.
pub fn open_center_tab(app: &mut App, kind: TabKind) {
    match app.ui.shown() {
        Some(ws) => {
            if app.ui.page != Page::Work {
                app.ui.page = Page::Work;
            }
            app.ui.open_tab(ws, kind);
        }
        None => app.toast_info("먼저 작업 공간을 고르세요"),
    }
}

/// What closing a terminal tab does to its run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseRun {
    /// Only the tab goes; the run continues (AI CLIs, runs that are not alive).
    Keep,
    /// Explicitly confirmed stop.
    Stop(RunIdentity),
    /// The host must still find this shell at its prompt before it may stop it automatically.
    Check(RunIdentity),
    /// A shell runs a command: ask whether to keep it running or stop it.
    Ask,
}

/// Closing a tab keeps AI CLIs running. A shell stops like a terminal window does, unless a
/// command runs in it; unknown state keeps the run.
pub fn close_run(tool: Tool, live: Option<&SessionLive>) -> CloseRun {
    if tool.is_agent() {
        return CloseRun::Keep;
    }
    match live {
        Some(l) if matches!(l.phase, Phase::Starting | Phase::Running) => match l.run {
            Some(run) if !l.foreground_job => CloseRun::Check(run),
            _ => CloseRun::Ask,
        },
        _ => CloseRun::Keep,
    }
}

/// Close a tab (×, ⌘W). A terminal tab follows [`close_run`]; other runs and all records continue.
pub fn close_tab(app: &mut App, ws: WsKey, id: TabId) {
    close_tab_as(app, ws, id, None);
}

/// "탭 닫기 (실행 유지)": close a tab and keep its run going, whatever it is.
pub fn close_tab_keep_running(app: &mut App, ws: WsKey, id: TabId) {
    close_tab_as(app, ws, id, Some(CloseRun::Keep));
}

/// Close a tab; `run` overrides what happens to a terminal's run (None: decide by [`close_run`]).
pub fn close_tab_as(app: &mut App, ws: WsKey, id: TabId, run: Option<CloseRun>) {
    crate::views::notes::flush(app, crate::views::notes::model::Flush::TabClose);
    let kind = app.ui.tabset(&ws).and_then(|s| s.tabs.iter().find(|t| t.id == id)).map(|t| t.kind.clone());
    // A document with unsaved edits asks first (저장 / 편집 유지 / 버리기).
    if let Some(TabKind::Doc { ws: doc_ws, path }) = &kind
        && crate::views::docs::ask_before_close(app, ws, id, *doc_ws, path)
    {
        return;
    }
    if let Some(TabKind::Terminal { host, session }) = kind.filter(|_| ws != WsKey::GATHER) {
        let list = super::data::all_sessions(app, host).data;
        let info = list.as_ref().and_then(|l| l.iter().find(|s| s.session.id == session));
        let live = info.and_then(|s| super::data::live_of(app, host, s));
        let run = run.unwrap_or_else(|| info.map_or(CloseRun::Keep, |s| close_run(s.session.tool, live.as_ref())));
        let ask = super::modal::CloseShellAsk { ws, tab: id, host, session, run: live.and_then(|l| l.run) };
        match run {
            CloseRun::Ask => {
                app.shell.modal.close_shell = Some(ask);
                return;
            }
            CloseRun::Check(expected) => {
                if app.shell.modal.checking_shell.insert((ws, id)) {
                    app.hub.call::<SessionsCloseIdleShell>(
                        host,
                        CloseIdleShell { id: session, run: expected },
                        move |app, res| {
                            app.shell.modal.checking_shell.remove(&(ws, id));
                            shell_close_reply(app, ask, res);
                        },
                    );
                }
                return;
            }
            CloseRun::Stop(expected) => {
                stop_observed(app, host, session, Some(expected), AfterStop::Hide, move |app, res| match res {
                    Ok(()) => app.ui.close_tab(&ws, id),
                    Err(e) => app.toast_error(&format!("셸을 종료하지 못했어요. {}", e.message)),
                });
                return;
            }
            CloseRun::Keep => {}
        }
        app.hub.send::<SessionsUpdate>(host, SessionUpdate { id: session, hidden: Some(true), ..Default::default() });
    }
    app.ui.close_tab(&ws, id);
}

fn shell_close_reply(app: &mut App, ask: super::modal::CloseShellAsk, result: Result<CloseShellResult, RpcError>) {
    let kind = TabKind::Terminal { host: ask.host, session: ask.session };
    if !app.ui.tabset(&ask.ws).is_some_and(|set| set.tabs.iter().any(|tab| tab.id == ask.tab && tab.kind == kind)) {
        return;
    }
    match result {
        Ok(CloseShellResult::Stopped) => app.ui.close_tab(&ask.ws, ask.tab),
        Ok(CloseShellResult::Confirm) => app.shell.modal.close_shell = Some(ask),
        Err(e) if e.code == codes::UNKNOWN_METHOD || e.code == codes::BUSY => app.shell.modal.close_shell = Some(ask),
        Err(e) => app.toast_error(&format!("셸 종료를 확인하지 못했어요. {}", e.message)),
    }
}

/// Start a CLI in a workspace and open its tab.
pub fn start_session(app: &mut App, ws: WsKey, project: ProjectId, tool: Tool, title: Option<String>) {
    start_session_in_pane(app, ws, project, tool, title, None);
}

pub(super) fn start_session_in_pane(
    app: &mut App,
    ws: WsKey,
    project: ProjectId,
    tool: Tool,
    title: Option<String>,
    pane: Option<super::panes::Target>,
) {
    let gathering = app.ui.gathering;
    let set = app.ui.place_for(ws);
    let pane = pane.or_else(|| app.ui.tabset(&set).and_then(|set| set.focused_pane).map(super::panes::Target::Replace));
    let (cols, rows) = if let Some(target) = pane {
        let Some(grid) = super::panes::target_grid(app, set, target) else {
            app.toast_info(super::panes::TOO_SMALL);
            return;
        };
        grid
    } else {
        app.shell.center.terminal_grid()
    };
    app.shell.center.starting = Some(tool);
    let params = StartSession {
        workspace_id: ws.id,
        tool,
        title,
        initial_prompt: None,
        parent_id: None,
        role: None,
        cols,
        rows,
        chat: crate::views::assistant::chat::for_new(app, ws.host, tool),
    };
    app.hub.call::<SessionsStart>(ws.host, params, move |app, res| {
        app.shell.center.starting = None;
        match res {
            Ok(info) => {
                app.shell.modal.last_tool = Some(tool);
                if gathering && app.ui.gathering {
                    super::gather::started(app, ws, info.session.id, pane);
                    return;
                }
                if gathering {
                    // The person went to a project meanwhile: it waits in 모아 보기 too.
                    app.ui.ensure_tab(WsKey::GATHER, TabKind::Terminal { host: ws.host, session: info.session.id });
                    app.ui.tabset_mut(&WsKey::GATHER).repair();
                }
                if let Some(pane) = pane.filter(|_| !gathering) {
                    select_workspace(app, project, ws);
                    app.shell.center.note_opened(info.session.id);
                    let kind = TabKind::Terminal { host: ws.host, session: info.session.id };
                    let id = app.ui.ensure_tab(ws, kind);
                    if !super::panes::place_tab(app, ws, id, pane) {
                        app.toast_info("시작한 CLI는 탭 막대에 있어요");
                    }
                } else {
                    open_session(app, project, ws, info.session.id, false);
                }
            }
            Err(e) => app.toast_error(&format!("{} 시작하지 못했어요: {}", josa::eul_reul(tool.label()), e.message)),
        }
    });
}

pub fn stop_session(app: &mut App, host: HostKey, id: SessionId) {
    let run = observed_run(app, host, id);
    stop_observed(app, host, id, run, AfterStop::Keep, report_stop);
}

pub(crate) fn observed_run(app: &mut App, host: HostKey, id: SessionId) -> Option<RunIdentity> {
    let list = super::data::all_sessions(app, host).data?;
    super::data::live_of(app, host, list.iter().find(|s| s.session.id == id)?)?.run
}

pub(crate) fn report_stop(app: &mut App, result: Result<(), RpcError>) {
    if let Err(e) = result {
        app.toast_error(&e.message);
    }
}

pub(crate) fn stop_observed(
    app: &mut App,
    host: HostKey,
    id: SessionId,
    run: Option<RunIdentity>,
    after: AfterStop,
    done: impl FnOnce(&mut App, Result<(), RpcError>) + Send + 'static,
) {
    let Some(run) = run else {
        done(app, Err(RpcError::invalid("실행을 식별할 수 없어요. 실행 관리자와 현재 세션 상태를 확인해 주세요")));
        return;
    };
    app.hub.call::<SessionsStopObserved>(
        host,
        StopObserved { stop: Stop { id, force: false }, run, after },
        move |app, res| done(app, res.map_err(guard_error)),
    );
}

pub(crate) fn guard_error(e: RpcError) -> RpcError {
    if e.code == codes::UNKNOWN_METHOD {
        RpcError::new(codes::UNSUPPORTED, "실행을 확인하려면 해당 기기의 실행 관리자를 업데이트해 주세요")
    } else {
        e
    }
}

pub(crate) fn restart_error(result: Result<SessionInfo, RpcError>) -> Option<String> {
    match result {
        Ok(info) => info.live.and_then(|live| live.error),
        Err(e) => Some(guard_error(e).message),
    }
}

/// Run an ended session again: resume the same conversation or start a new process.
pub fn restart_session(app: &mut App, host: HostKey, id: SessionId, resume: bool) {
    let (cols, rows) = app.shell.center.terminal_grid();
    let list = super::data::all_sessions(app, host).data;
    let Some(info) = list.as_ref().and_then(|l| l.iter().find(|s| s.session.id == id)) else {
        app.toast_error("세션 정보를 불러온 뒤 다시 시도해 주세요");
        return;
    };
    let expected = ExpectedRun::ended(info);
    app.hub.call::<SessionsRestartObserved>(
        host,
        RestartObserved { restart: Restart { id, resume, cols, rows }, expected },
        move |app, res| {
            if let Some(error) = restart_error(res) {
                let what = if resume { "같은 대화를 재개하지" } else { "새로 실행하지" };
                app.toast_error(&format!("{what} 못했어요: {error}"));
            }
        },
    );
}

/// Go on with the conversation of a run that went away with its host (`views::lifecycle`). Why a CLI
/// did not start is said in its terminal.
pub(crate) fn continue_session(app: &mut App, host: HostKey, info: &SessionInfo) {
    let (cols, rows) = app.shell.center.terminal_grid();
    let restart = Restart { id: info.session.id, resume: true, cols, rows };
    let title = info.session.title.clone();
    app.hub.call::<SessionsRestartObserved>(
        host,
        RestartObserved { restart, expected: ExpectedRun::ended(info) },
        move |app, res| {
            if let Err(e) = res {
                app.toast_error(&format!(
                    "{} 이어서 열지 못했어요: {}",
                    josa::eul_reul(&title),
                    guard_error(e).message
                ));
            }
        },
    );
}

pub fn set_favorite(app: &mut App, id: ProjectId, favorite: bool) {
    app.hub
        .send::<ProjectsUpdate>(HostKey::Local, ProjectUpdate { id, favorite: Some(favorite), ..Default::default() });
}

/// Hide a project from the list. Runs, records and the folder stay.
pub fn archive_project(app: &mut App, id: ProjectId, name: &str) {
    let name = name.to_string();
    app.hub.call::<ProjectsUpdate>(
        HostKey::Local,
        ProjectUpdate { id, archived: Some(true), ..Default::default() },
        move |app, res| match res {
            Ok(_) => {
                if app.ui.selected_project == Some(id) {
                    app.ui.selected_project = None;
                    app.ui.selected_ws = None;
                }
                app.toast_info(&format!("{} 목록에서 숨겼어요. 폴더를 다시 열면 돌아와요", josa::eul_reul(&name)));
            }
            Err(e) => app.toast_error(&e.message),
        },
    );
}

/// Hide a workspace from the list. Its folder and records stay.
pub fn archive_workspace(app: &mut App, ws: WsKey, name: &str) {
    let name = name.to_string();
    app.hub.call::<WorkspacesUpdate>(
        HostKey::Local,
        WorkspaceUpdate { id: ws.id, archived: Some(true), ..Default::default() },
        move |app, res| match res {
            Ok(_) => {
                if app.ui.selected_ws == Some(ws) {
                    app.ui.selected_ws = None;
                }
                app.toast_info(&format!("{name} 공간을 목록에서 숨겼어요. 폴더와 기록은 그대로예요"));
            }
            Err(e) => app.toast_error(&e.message),
        },
    );
}

/// Show a folder or file in Finder (or the platform file manager).
pub fn reveal(app: &mut App, path: &str) {
    if !std::path::Path::new(path).exists() {
        app.toast_error(&format!("폴더를 찾을 수 없어요: {path}"));
        return;
    }
    #[cfg(target_os = "macos")]
    let r = std::process::Command::new("open").arg(path).spawn();
    #[cfg(not(target_os = "macos"))]
    let r = std::process::Command::new("xdg-open").arg(path).spawn();
    if let Err(e) = r {
        app.toast_error(&format!("파일 관리자를 열지 못했어요: {e}"));
    }
}

pub fn copy_path(app: &mut App, ctx: &egui::Context, path: &str) {
    ctx.copy_text(path.to_string());
    app.toast(crate::state::ToastKind::Success, "경로를 복사했어요");
}

pub fn toggle_right(app: &mut App, panel: RightPanel) {
    let target = app.ui.focused_session().map(|(host, session)| crate::state::PanelTarget { host, session });
    toggle_panel_target(app, panel, target);
}

pub fn toggle_panel_target(app: &mut App, tab: RightPanel, target: Option<crate::state::PanelTarget>) {
    app.ui.sync_panel();
    if app.ui.panel_entry_matches(tab, target) {
        if let Some(ctx) = app.shell.center.ctx() {
            super::right::close(app, &ctx);
        } else {
            app.ui.right = None;
        }
    } else {
        app.ui.show_panel_root(tab, target);
    }
}

pub fn new_session(app: &mut App) {
    match app.ui.selected_ws {
        Some(ws) => app.ui.modal = Some(Modal::NewSession { ws }),
        None => app.toast_info("먼저 작업 공간을 고르세요"),
    }
}

pub fn open_settings(app: &mut App, section: Option<crate::state::SettingsSection>) {
    app.ui.page = Page::Settings;
    if let Some(s) = section {
        app.ui.settings_section = s;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live(phase: Phase, foreground_job: bool) -> SessionLive {
        SessionLive {
            last_run: None,
            exit_record_pending: false,
            run: None,
            id: uuid::Uuid::new_v4(),
            phase,
            busy: false,
            attention: None,
            last_output_at: None,
            cols: 80,
            rows: 24,
            pid: Some(1),
            input_owner: None,
            unread: false,
            error: None,
            error_kind: None,
            retry_resume: None,
            input_owner_client: None,
            foreground_job,
            input_prompt: false,
            leftovers: Vec::new(),
        }
    }

    #[test]
    fn an_assistant_session_opens_in_the_panel_not_a_tab() {
        use crate::views::assistant::tests::{conversation, seed};
        let ctx = egui::Context::default();
        let mut app = App::offline(&ctx);
        let assistant = conversation(Tool::Claude, 5, None);
        let worker = conversation(Tool::Claude, 1, None);
        seed(&mut app, vec![assistant.clone()]);
        let ws = WsKey { host: HostKey::Local, id: assistant.session.workspace_id };
        open_session(&mut app, assistant.session.project_id, ws, assistant.session.id, false);
        assert_eq!(app.ui.right, Some(RightPanel::Assistant));
        assert_eq!(app.ui.assistant_session, Some(assistant.session.id));
        assert!(app.ui.tabset(&ws).is_none_or(|s| s.tabs.is_empty()), "no center tab for the assistant");
        // A worker running in the assistant's folder is not the assistant: it opens as a tab.
        open_session(&mut app, assistant.session.project_id, ws, worker.session.id, false);
        let kind = TabKind::Terminal { host: HostKey::Local, session: worker.session.id };
        assert!(app.ui.tabset(&ws).is_some_and(|s| s.tabs.iter().any(|t| t.kind == kind)));
        assert_eq!(app.ui.assistant_session, Some(assistant.session.id));
    }

    fn center_tabs(app: &App, ws: WsKey) -> Vec<TabKind> {
        app.ui.tabset(&ws).map(|s| s.tabs.iter().map(|t| t.kind.clone()).collect()).unwrap_or_default()
    }

    /// The same project and workspace as `of`.
    fn beside(of: &SessionInfo, minutes_ago: i64) -> SessionInfo {
        let mut s = crate::views::assistant::tests::conversation(Tool::Claude, minutes_ago, None);
        (s.session.project_id, s.session.workspace_id) = (of.session.project_id, of.session.workspace_id);
        s
    }

    #[test]
    fn an_assistant_conversation_opened_before_the_list_arrives_still_opens_in_the_panel() {
        use crate::views::assistant::tests::{conversation, seed, seed_projects};
        use runwick_core::api::projects::ProjectKind;
        let ctx = egui::Context::default();
        let mut app = App::offline(&ctx);
        let assistant = conversation(Tool::Claude, 5, None);
        let ws = WsKey { host: HostKey::Local, id: assistant.session.workspace_id };
        open_session(&mut app, assistant.session.project_id, ws, assistant.session.id, false);
        assert!(center_tabs(&app, ws).is_empty(), "no center tab while it is not known");
        assert_ne!(app.ui.selected_ws, Some(ws), "the assistant's workspace is not selected");
        crate::views::assistant::tick(&mut app);
        seed(&mut app, vec![assistant.clone()]);
        crate::views::assistant::tick(&mut app);
        assert_eq!(app.ui.right, Some(RightPanel::Assistant), "the click is not lost");
        assert_eq!(app.ui.assistant_session, Some(assistant.session.id));
        assert!(center_tabs(&app, ws).is_empty());
        assert_ne!(app.ui.selected_ws, Some(ws));

        // An ordinary project's session never waits for the list, and a later open replaces one
        // that waits.
        let mut app = App::offline(&ctx);
        let ordinary = conversation(Tool::Claude, 1, None);
        seed_projects(&mut app, &[(ordinary.session.project_id, ProjectKind::Normal)]);
        open_session(&mut app, assistant.session.project_id, ws, assistant.session.id, false);
        let other = WsKey { host: HostKey::Local, id: ordinary.session.workspace_id };
        open_session(&mut app, ordinary.session.project_id, other, ordinary.session.id, false);
        let kind = TabKind::Terminal { host: HostKey::Local, session: ordinary.session.id };
        assert_eq!(center_tabs(&app, other), [kind], "opens at once");
        seed(&mut app, vec![assistant.clone()]);
        crate::views::assistant::tick(&mut app);
        assert_eq!(app.ui.right, None, "the earlier open no longer applies");
        assert_eq!(app.ui.selected_ws, Some(other));

        // Before the projects arrive too: it opens as soon as they say the project is ordinary.
        let mut app = App::offline(&ctx);
        open_session(&mut app, ordinary.session.project_id, other, ordinary.session.id, false);
        assert!(center_tabs(&app, other).is_empty());
        seed_projects(&mut app, &[(ordinary.session.project_id, ProjectKind::Normal)]);
        crate::views::assistant::tick(&mut app);
        let kind = TabKind::Terminal { host: HostKey::Local, session: ordinary.session.id };
        assert_eq!(center_tabs(&app, other), [kind], "without waiting for the assistant list");
    }

    #[test]
    fn a_hand_off_of_the_assistant_opens_in_the_panel_even_before_the_list_arrives() {
        use crate::views::assistant::tests::{conversation, seed};
        let ctx = egui::Context::default();
        let mut app = App::offline(&ctx);
        let old = conversation(Tool::Claude, 5, None);
        let new = beside(&old, 0);
        let ws = WsKey { host: HostKey::Local, id: old.session.workspace_id };
        handed_off(&mut app, HostKey::Local, old.session.id, new.clone());
        assert!(center_tabs(&app, ws).is_empty(), "no center tab while it is not known");
        // The list may not have the new conversation yet: the earlier one decides.
        seed(&mut app, vec![old.clone()]);
        crate::views::assistant::tick(&mut app);
        assert_eq!(app.ui.right, Some(RightPanel::Assistant));
        assert_eq!(app.ui.assistant_session, Some(new.session.id));
        assert!(center_tabs(&app, ws).is_empty());
        // A hand-off of a worker in the assistant's folder opens as a tab.
        let worker = beside(&old, 3);
        let next = beside(&old, 0);
        handed_off(&mut app, HostKey::Local, worker.session.id, next.clone());
        let kind = TabKind::Terminal { host: HostKey::Local, session: next.session.id };
        assert_eq!(center_tabs(&app, ws), [kind]);
        assert_eq!(app.ui.assistant_session, Some(new.session.id));
    }

    #[test]
    fn closing_a_tab_stops_an_idle_shell_asks_for_a_busy_one_and_keeps_ai_clis() {
        let expected = RunIdentity { instance: uuid::Uuid::new_v4(), seq: 1 };
        for phase in [Phase::Starting, Phase::Running] {
            let mut idle = live(phase, false);
            assert_eq!(close_run(Tool::Shell, Some(&idle)), CloseRun::Ask, "older host supplied no identity");
            idle.run = Some(expected);
            assert_eq!(close_run(Tool::Shell, Some(&idle)), CloseRun::Check(expected));
        }
        assert_eq!(close_run(Tool::Shell, Some(&live(Phase::Running, true))), CloseRun::Ask);
        for phase in [Phase::Exited, Phase::NotRunning] {
            assert_eq!(close_run(Tool::Shell, Some(&live(phase, false))), CloseRun::Keep, "{phase:?}");
        }
        assert_eq!(close_run(Tool::Shell, None), CloseRun::Keep, "unknown state keeps the run");
        for tool in [Tool::Claude, Tool::Codex] {
            assert_eq!(close_run(tool, Some(&live(Phase::Running, true))), CloseRun::Keep, "{tool:?}");
            assert_eq!(close_run(tool, Some(&live(Phase::Running, false))), CloseRun::Keep, "{tool:?}");
        }
    }

    #[test]
    fn a_refused_guard_or_an_older_host_keeps_the_shell_tab_until_the_person_decides() {
        let mut app = App::offline(&egui::Context::default());
        let ws = WsKey { host: HostKey::Local, id: uuid::Uuid::new_v4() };
        let session = uuid::Uuid::new_v4();
        let tab = app.ui.open_tab(ws, TabKind::Terminal { host: ws.host, session });
        let ask = || super::super::modal::CloseShellAsk { ws, tab, host: ws.host, session, run: None };
        for result in [Ok(CloseShellResult::Confirm), Err(RpcError::new(codes::UNKNOWN_METHOD, "older host"))] {
            shell_close_reply(&mut app, ask(), result);
            assert_eq!(app.shell.modal.close_shell.take().unwrap().tab, tab);
            assert!(app.ui.tabset(&ws).unwrap().tabs.iter().any(|t| t.id == tab));
        }
        shell_close_reply(&mut app, ask(), Ok(CloseShellResult::Stopped));
        assert!(!app.ui.tabset(&ws).is_some_and(|set| set.tabs.iter().any(|t| t.id == tab)));
        shell_close_reply(&mut app, ask(), Ok(CloseShellResult::Confirm));
        assert!(app.shell.modal.close_shell.is_none(), "a late reply cannot reopen a closed tab's dialog");
    }
}
