//! Going to a place: when the assistant asks (`assistant.show`) and when a card's [이동] is
//! pressed. It uses the window's own actions and never starts, resumes, unarchives or creates
//! anything; a place the window cannot reach shows what the window offers for it, or a toast.

use crate::App;
use crate::client::HostKey;
use crate::shell::{actions, data};
use crate::state::WsKey;
use runwick_core::api::assistant::{CardTarget, EVENT_SHOW, ShowRequest};
use runwick_core::api::projects::ById;
use runwick_core::api::sessions::{SessionInfo, SessionsGet};
use serde_json::Value;

/// What a request opens, as the window already opens such things.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Show {
    Project,
    Workspace,
    Session,
    /// A delegated session: the window shows workers in the right panel.
    Worker,
}

/// The most specific place a request names. `session` is the request's session when it is known.
pub fn plan(req: &ShowRequest, session: Option<&SessionInfo>) -> Show {
    match (req.session_id, session) {
        (Some(_), Some(info)) if info.session.parent_id.is_some() => Show::Worker,
        (Some(_), Some(_)) => Show::Session,
        _ if req.workspace_id.is_some() => Show::Workspace,
        _ => Show::Project,
    }
}

/// Only the window handles it: the host sends it to windows alone.
pub fn on_event(app: &mut App, host: HostKey, topic: &str, data: &Value) {
    if host != HostKey::Local || topic != EVENT_SHOW {
        return;
    }
    let Ok(req) = serde_json::from_value::<ShowRequest>(data.clone()) else { return };
    go(
        app,
        &CardTarget {
            project_id: Some(req.project_id),
            workspace_id: req.workspace_id,
            session_id: req.session_id,
            note_id: None,
        },
    );
}

/// What a target turned out to be, once the window knows about it.
enum Step {
    /// The window has not loaded what it needs yet.
    Wait,
    Missing(&'static str),
    /// An archived session: the archive list of its workspace.
    Archived(uuid::Uuid, WsKey),
    Open {
        req: ShowRequest,
        show: Show,
        hidden: bool,
    },
}

/// Go to the most specific place `target` has: its session, else its workspace, else its project.
pub fn go(app: &mut App, target: &CardTarget) {
    app.feat.assistant.show_waiting = None;
    match resolve(app, target) {
        Step::Wait => app.feat.assistant.show_waiting = Some(target.clone()),
        Step::Missing(what) => app.toast_info(what),
        Step::Archived(project, ws) => {
            actions::select_workspace(app, project, ws);
            actions::show_archived_sessions(app, ws);
        }
        Step::Open { req, show, hidden } => open(app, &req, show, hidden),
    }
}

/// Every frame: a request that waited for the window's lists goes on when they arrive.
pub fn tick(app: &mut App) {
    if let Some(target) = app.feat.assistant.show_waiting.take() {
        go(app, &target);
    }
}

fn resolve(app: &mut App, target: &CardTarget) -> Step {
    if let Some(id) = target.session_id {
        let q = app.hub.query::<SessionsGet>(HostKey::Local, &ById { id });
        return match (q.data, q.error) {
            (Some(info), _) if info.session.archived => {
                Step::Archived(info.session.project_id, WsKey { host: HostKey::Local, id: info.session.workspace_id })
            }
            (Some(info), _) => {
                let req = ShowRequest {
                    project_id: info.session.project_id,
                    workspace_id: Some(info.session.workspace_id),
                    session_id: Some(id),
                };
                Step::Open { show: plan(&req, Some(&info)), hidden: info.session.hidden, req }
            }
            (None, Some(_)) => Step::Missing("그 세션을 찾지 못했어요"),
            (None, None) => Step::Wait,
        };
    }
    if let Some(id) = target.workspace_id {
        let Some(list) = data::workspaces(app).data else { return Step::Wait };
        let Some(w) = list.iter().find(|w| w.id == id && !w.archived) else {
            return Step::Missing("그 작업 공간을 찾지 못했어요");
        };
        let req = ShowRequest { project_id: w.project_id, workspace_id: Some(id), session_id: None };
        return Step::Open { show: plan(&req, None), hidden: false, req };
    }
    if let Some(id) = target.project_id {
        let (Some(projects), Some(_)) = (data::projects(app).data, data::workspaces(app).data) else {
            return Step::Wait;
        };
        if !data::visible_projects(&projects).any(|p| p.id == id) {
            return Step::Missing("그 프로젝트를 찾지 못했어요");
        }
        let req = ShowRequest { project_id: id, workspace_id: None, session_id: None };
        return Step::Open { show: plan(&req, None), hidden: false, req };
    }
    Step::Missing("이동할 곳이 없어요")
}

fn open(app: &mut App, req: &ShowRequest, show: Show, hidden: bool) {
    let ws = |id| WsKey { host: HostKey::Local, id };
    match (show, req.workspace_id, req.session_id) {
        (Show::Session, Some(w), Some(session)) => actions::open_session(app, req.project_id, ws(w), session, hidden),
        (Show::Worker, Some(w), Some(session)) => {
            actions::select_workspace(app, req.project_id, ws(w));
            crate::views::collab::open_worker(app, HostKey::Local, session);
        }
        (Show::Workspace, Some(w), _) => actions::select_workspace(app, req.project_id, ws(w)),
        _ => actions::select_project(app, req.project_id),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{Page, TabKind};
    use crate::views::assistant::tests::{conversation, seed_projects};
    use runwick_core::api::projects::{ProjectKind, WorkspaceQuery, WorkspacesList};
    use runwick_core::api::sessions::Tool;
    use runwick_core::rpc::{RpcError, codes};

    fn request(workspace: bool, session: bool) -> ShowRequest {
        ShowRequest {
            project_id: uuid::Uuid::new_v4(),
            workspace_id: workspace.then(uuid::Uuid::new_v4),
            session_id: session.then(uuid::Uuid::new_v4),
        }
    }

    #[test]
    fn plan_picks_the_most_specific_place() {
        let info = conversation(Tool::Claude, 1, None);
        let mut worker = info.clone();
        worker.session.parent_id = Some(uuid::Uuid::new_v4());
        assert_eq!(plan(&request(true, true), Some(&info)), Show::Session);
        assert_eq!(plan(&request(true, true), Some(&worker)), Show::Worker);
        assert_eq!(plan(&request(true, false), None), Show::Workspace);
        assert_eq!(plan(&request(false, false), None), Show::Project);
        assert_eq!(plan(&request(true, true), None), Show::Workspace, "an unknown session falls back");
    }

    fn work_window(app: &mut App) -> (SessionInfo, WsKey) {
        let info = conversation(Tool::Claude, 5, None);
        seed_projects(app, &[(info.session.project_id, ProjectKind::Normal)]);
        let ws = WsKey { host: HostKey::Local, id: info.session.workspace_id };
        app.ui.page = Page::Work;
        app.ui.selected_project = Some(info.session.project_id);
        app.ui.selected_ws = Some(ws);
        (info, ws)
    }

    fn seed_session(app: &mut App, info: &SessionInfo) {
        app.hub.seed::<SessionsGet>(HostKey::Local, &ById { id: info.session.id }, info.clone());
    }

    fn requests_sent(app: &mut App) -> usize {
        app.hub.pump().1.len()
    }

    fn tabs(app: &App, ws: WsKey) -> Vec<TabKind> {
        app.ui.tabset(&ws).map(|s| s.tabs.iter().map(|t| t.kind.clone()).collect()).unwrap_or_default()
    }

    #[test]
    fn a_show_request_for_a_missing_session_shows_a_toast() {
        let ctx = egui::Context::default();
        let mut app = App::offline(&ctx);
        let id = uuid::Uuid::new_v4();
        app.hub.seed_error::<SessionsGet>(HostKey::Local, &ById { id }, RpcError::new(codes::NOT_FOUND, "no"));
        let data = serde_json::to_value(ShowRequest {
            project_id: uuid::Uuid::new_v4(),
            workspace_id: Some(uuid::Uuid::new_v4()),
            session_id: Some(id),
        })
        .unwrap();
        on_event(&mut app, HostKey::Local, EVENT_SHOW, &data);
        assert_eq!(app.toasts.len(), 1);
        assert!(app.toasts[0].text.contains("찾지 못했어요"));
        assert!(app.feat.assistant.show_waiting.is_none());
    }

    #[test]
    fn a_request_waits_for_what_the_window_has_not_loaded_yet() {
        let ctx = egui::Context::default();
        let mut app = App::offline(&ctx);
        let (info, ws) = work_window(&mut app);
        let target = CardTarget { session_id: Some(info.session.id), ..Default::default() };
        go(&mut app, &target);
        assert!(app.toasts.is_empty(), "not an error while the session is loading");
        assert!(tabs(&app, ws).is_empty());
        seed_session(&mut app, &info);
        tick(&mut app);
        assert_eq!(tabs(&app, ws), [TabKind::Terminal { host: HostKey::Local, session: info.session.id }]);
    }

    #[test]
    fn go_never_starts_or_unarchives_anything() {
        let ctx = egui::Context::default();
        let mut app = App::offline(&ctx);
        let (mut info, ws) = work_window(&mut app);
        info.session.archived = true;
        seed_session(&mut app, &info);
        go(&mut app, &CardTarget { session_id: Some(info.session.id), ..Default::default() });
        assert!(tabs(&app, ws).is_empty(), "no tab: an archived session is not brought back");
        assert!(matches!(app.shell.sidebar.archived_list(), Some(w) if w == ws), "the archived list opens instead");
        assert_eq!(requests_sent(&mut app), 0, "nothing was asked of the host");

        // A record synced from another computer opens as the record it is, and asks nothing.
        let mut synced = conversation(Tool::Claude, 3, Some("MacBook Air"));
        (synced.session.project_id, synced.session.workspace_id) = (info.session.project_id, info.session.workspace_id);
        seed_session(&mut app, &synced);
        go(&mut app, &CardTarget { session_id: Some(synced.session.id), ..Default::default() });
        assert_eq!(tabs(&app, ws), [TabKind::Terminal { host: HostKey::Local, session: synced.session.id }]);
        assert_eq!(requests_sent(&mut app), 0);
    }

    #[test]
    fn go_picks_the_most_specific_id_it_has() {
        let ctx = egui::Context::default();
        let mut app = App::offline(&ctx);
        let (info, ws) = work_window(&mut app);
        seed_session(&mut app, &info);
        let target = CardTarget {
            project_id: Some(uuid::Uuid::new_v4()),
            workspace_id: Some(uuid::Uuid::new_v4()),
            session_id: Some(info.session.id),
            note_id: None,
        };
        go(&mut app, &target);
        assert_eq!(tabs(&app, ws).len(), 1, "the session wins over the ids beside it");
        // A workspace that is not in the list is reported, not guessed.
        app.hub.seed::<WorkspacesList>(HostKey::Local, &WorkspaceQuery::default(), Vec::new());
        go(&mut app, &CardTarget { workspace_id: Some(uuid::Uuid::new_v4()), ..Default::default() });
        assert_eq!(app.toasts.len(), 1);
        go(&mut app, &CardTarget::default());
        assert_eq!(app.toasts.len(), 2, "a target with no place says so");
    }
}
