//! The assistant's tab in the right panel (docs/assistant.md §4.3): the CLI conversation that
//! operates Runwick for the person, the same whichever project is shown. `⌘J`, the top bar button
//! and the palette's `비서 열기` open and close it; a session that is the assistant opens here
//! instead of in a center tab, from wherever it is opened.
//!
//! Who the assistant is comes only from `assistant.get`: a worker in the assistant's folder is not
//! it. The list is loaded from the first frame; an open that comes before it waits for it, unless
//! the session's project is an ordinary one (only the assistant's projects hold its conversations).
//! The center never shows an assistant conversation. Nothing starts by itself: only `비서 시작`
//! and `새 대화` start a conversation, and a conversation that is not running offers the
//! terminal's own restart and resume controls.

pub mod cards;
pub mod chat;
pub mod focus;
mod panel;
pub mod show;

pub use panel::{card_area, show};

use crate::App;
use crate::client::{HostKey, Query};
use crate::state::{Page, RightPanel, WsKey};
use runwick_core::api::assistant::{AssistantGet, AssistantStart, AssistantState, CardTarget, StartAssistant};
use runwick_core::api::host::{KvGet, KvKey};
use runwick_core::api::projects::{ProjectId, ProjectKind};
use runwick_core::api::sessions::{SessionId, SessionInfo, Tool};

/// Grid for a start before the tab was ever drawn (it records its own before any start button):
/// about the default assistant width.
const FALLBACK_GRID: (u16, u16) = (70, 30);

#[derive(Default)]
pub struct State {
    /// The CLI picked for the next start; `None` follows the setting ([`tool`]).
    chosen: Option<Tool>,
    /// A start is in flight, with this CLI.
    pub starting: Option<Tool>,
    /// The `새 대화` choice is open under the head.
    picking: bool,
    /// The conversation just started: shown until `assistant.get` lists it.
    fresh: Option<SessionInfo>,
    /// Give the conversation's box to write in, or its terminal, keyboard focus when it is next
    /// drawn.
    focus: bool,
    /// Terminal grid a new conversation gets in the tab (from the last draw).
    grid: Option<(u16, u16)>,
    /// An open that waits until it is known whether its session is the assistant.
    pub(crate) waiting: Option<Waiting>,
    /// What this window last told the host it looks at ([`focus`]).
    pub(crate) focus_report: focus::Reporter,
    /// A request to go somewhere that waits for the window's lists ([`show`]).
    pub(crate) show_waiting: Option<CardTarget>,
    /// The conversations that run as a chat ([`chat`]).
    pub(crate) chat: chat::State,
    /// The card strip under the terminal ([`cards`]).
    pub(crate) strip: cards::Strip,
}

/// Host key/value setting (`kv.get`/`kv.put`): the CLI a new assistant conversation starts with.
pub const TOOL_KEY: &str = "assistant.tool";

/// The CLIs the assistant can run, in the order they are offered.
pub const CHOICES: [Tool; 2] = [Tool::Claude, Tool::Codex];

/// The saved default CLI; anything unknown or missing is Claude Code.
pub fn default_tool(value: Option<&serde_json::Value>) -> Tool {
    CHOICES.into_iter().find(|t| value == Some(&tool_value(*t))).unwrap_or(Tool::Claude)
}

/// How the setting stores a CLI.
pub fn tool_value(tool: Tool) -> serde_json::Value {
    serde_json::to_value(tool).unwrap_or_default()
}

/// The CLI `비서 시작` and `새 대화` offer first: this start's pick, else the setting.
pub fn tool(app: &mut App) -> Tool {
    if let Some(tool) = app.feat.assistant.chosen {
        return tool;
    }
    let key = KvKey { key: TOOL_KEY.into() };
    let saved = app.hub.query::<KvGet>(HostKey::Local, &key).data;
    default_tool(saved.as_deref().and_then(Option::as_ref))
}

/// Pick the CLI for the next start only; the setting stays.
pub fn choose(app: &mut App, tool: Tool) {
    app.feat.assistant.chosen = Some(tool);
}

/// The start is done or given up: the next one begins from the setting again.
pub fn forget_choice(app: &mut App) {
    app.feat.assistant.chosen = None;
}

/// What waits for `assistant.get` ([`tick`] carries it out once it is known).
pub(crate) enum Waiting {
    /// [`crate::shell::actions::open_session`].
    Open { project: ProjectId, ws: WsKey, session: SessionId, hidden: bool },
    /// The result of a hand-off of `from` ([`crate::shell::actions::handed_off`]).
    HandedOff { host: HostKey, from: SessionId, info: Box<SessionInfo> },
}

/// `assistant.get`: this computer's assistant conversations and the ones synced from other
/// computers, newest first.
pub fn conversations(app: &mut App) -> Query<AssistantState> {
    app.hub.query::<AssistantGet>(HostKey::Local, &())
}

/// Whether `session` (of `project` on `host`) is an assistant conversation, that is listed by
/// `assistant.get`; `None` while that cannot be known yet. Only this computer's projects of the
/// assistant kind hold its conversations, so a session elsewhere is known without the list.
pub fn identify(app: &mut App, host: HostKey, project: ProjectId, session: SessionId) -> Option<bool> {
    if host != HostKey::Local {
        return Some(false);
    }
    if let Some(state) = conversations(app).data {
        return Some(state.conversations.iter().any(|c| c.session.id == session));
    }
    ordinary(app, project).then_some(false)
}

/// The assistant conversations the center leaves out of `ws`; `None` while that cannot be known
/// yet (the center then waits).
pub fn kept_out(app: &mut App, ws: WsKey) -> Option<Vec<SessionId>> {
    if ws.host != HostKey::Local {
        return Some(Vec::new());
    }
    if let Some(state) = conversations(app).data {
        return Some(state.conversations.iter().map(|c| c.session.id).collect());
    }
    let list = crate::shell::data::workspaces(app).data?;
    let project = crate::shell::data::find_ws(&list, &ws)?.project_id;
    ordinary(app, project).then(Vec::new)
}

/// A project of this computer known to be an ordinary one (not the assistant's).
fn ordinary(app: &mut App, project: ProjectId) -> bool {
    let projects = crate::shell::data::projects(app).data;
    projects.is_some_and(|list| list.iter().any(|p| p.id == project && p.kind == ProjectKind::Normal))
}

/// Every frame, from the shell: the window's focus, then [`tick`].
pub fn frame(app: &mut App, ctx: &egui::Context) {
    focus::track_window(app, ctx);
    tick(app);
}

/// Every frame: keep `assistant.get` loaded from the start, and carry out a waiting open as soon
/// as it is known where it goes (the list arrived, or the session's project is an ordinary one).
/// One that still cannot tell waits again.
pub fn tick(app: &mut App) {
    conversations(app);
    match app.feat.assistant.waiting.take() {
        Some(Waiting::Open { project, ws, session, hidden }) => {
            crate::shell::actions::open_session(app, project, ws, session, hidden)
        }
        Some(Waiting::HandedOff { host, from, info }) => crate::shell::actions::handed_off(app, host, from, *info),
        None => {}
    }
    show::tick(app);
    focus::report(app);
}

/// Host events: a request to show a place, and a (re)connection after which the host may not
/// know what this window looks at.
pub fn on_event(app: &mut App, host: HostKey, topic: &str, data: &serde_json::Value) {
    show::on_event(app, host, topic, data);
    chat::on_event(app, host, topic, data);
    if host == HostKey::Local && topic == crate::client::EVENT_CONN_READY {
        app.feat.assistant.focus_report.forget();
    }
}

/// Open the tab, showing `session` when given, and give its terminal keyboard focus.
pub fn open(app: &mut App, session: Option<SessionId>) {
    app.ui.page = Page::Work;
    if session.is_some() {
        app.ui.assistant_session = session;
    }
    app.ui.show_panel_root(RightPanel::Assistant, None);
    app.feat.assistant.focus = true;
}

/// `⌘J`, the top bar button and the palette: show a conversation that waits for an answer out
/// of sight ([`cards::unseen`]); otherwise close the tab when it shows, open it otherwise.
pub fn toggle(app: &mut App) {
    if let Some(asks) = cards::unseen(app) {
        let shown = shown(app).map(|s| s.session.id);
        open(app, (Some(asks) != shown).then_some(asks));
    } else if app.ui.page == Page::Work && app.ui.right == Some(RightPanel::Assistant) {
        crate::shell::actions::toggle_right(app, RightPanel::Assistant);
    } else {
        open(app, None);
    }
}

/// Start a new conversation with `tool`, sized to the tab's terminal. It takes over the open
/// work of the conversation shown when that one is this computer's.
pub fn start(app: &mut App, tool: Tool) {
    if app.feat.assistant.starting.is_some() {
        return;
    }
    let inherit_from = inherit_from(shown(app).as_ref());
    let (cols, rows) = app.feat.assistant.grid.unwrap_or(FALLBACK_GRID);
    app.feat.assistant.starting = Some(tool);
    let params = StartAssistant { tool, inherit_from, cols, rows, chat: true };
    app.hub.call::<AssistantStart>(HostKey::Local, params, move |app, res| {
        app.feat.assistant.starting = None;
        match res {
            Ok(info) => {
                app.feat.assistant.picking = false;
                forget_choice(app);
                show_started(app, info);
            }
            Err(e) => app.toast_error(&format!("비서를 시작하지 못했어요: {}", e.message)),
        }
    });
}

/// Show a new assistant conversation (started here, or handed over from an earlier one) even
/// before `assistant.get` lists it.
pub(crate) fn show_started(app: &mut App, info: SessionInfo) {
    let id = info.session.id;
    app.feat.assistant.fresh = Some(info);
    open(app, Some(id));
}

/// The conversation the tab shows, if any.
fn shown(app: &mut App) -> Option<SessionInfo> {
    let list = conversations(app).data.map(|s| s.conversations.clone()).unwrap_or_default();
    pick(&list, app.ui.assistant_session, app.feat.assistant.fresh.as_ref()).cloned()
}

/// The chosen conversation while it is listed (or was just started), otherwise this computer's
/// newest. A record from another computer shows only when chosen: nothing runs it here.
fn pick<'a>(
    list: &'a [SessionInfo],
    chosen: Option<SessionId>,
    fresh: Option<&'a SessionInfo>,
) -> Option<&'a SessionInfo> {
    let listed = chosen.and_then(|id| list.iter().find(|c| c.session.id == id));
    let started = fresh.filter(|f| Some(f.session.id) == chosen);
    listed.or(started).or_else(|| list.iter().find(|c| c.session.origin_device.is_none()))
}

/// A new conversation takes over from the one shown, never from another computer's record.
fn inherit_from(shown: Option<&SessionInfo>) -> Option<SessionId> {
    shown.filter(|s| s.session.origin_device.is_none()).map(|s| s.session.id)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::client::HostKey;
    use runwick_core::api::assistant::{AssistantGet, AssistantState};
    use runwick_core::api::projects::{ProjectKind, ProjectsList};

    pub(crate) fn conversation(tool: Tool, minutes_ago: i64, device: Option<&str>) -> SessionInfo {
        let created = runwick_core::now() - chrono::Duration::minutes(minutes_ago);
        serde_json::from_value(serde_json::json!({
            "session": {
                "id": uuid::Uuid::new_v4(), "project_id": uuid::Uuid::new_v4(),
                "workspace_id": uuid::Uuid::new_v4(), "title": "비서 대화", "title_user_set": false,
                "tool": tool, "provider_conv_id": null, "parent_id": null, "role": null, "cwd": "/",
                "created_at": created, "last_active_at": null, "ended_at": null, "exit_code": null,
                "hidden": false, "archived": false, "env_version": 0, "origin_device": device
            },
            "live": null
        }))
        .unwrap()
    }

    /// What `assistant.get` answers: conversations newest first.
    pub(crate) fn seed(app: &mut App, conversations: Vec<SessionInfo>) {
        let state = AssistantState { project_id: None, workspace_id: None, conversations };
        app.hub.seed::<AssistantGet>(HostKey::Local, &(), state);
    }

    /// What `projects.list` answers: one project of each given id and kind.
    pub(crate) fn seed_projects(app: &mut App, projects: &[(ProjectId, ProjectKind)]) {
        let list = projects
            .iter()
            .map(|(id, kind)| {
                serde_json::from_value(serde_json::json!({
                    "id": id, "name": "p", "root": "/tmp/p", "is_git": false, "favorite": false,
                    "archived": false, "created_at": runwick_core::now(), "last_opened_at": null, "kind": kind,
                }))
                .unwrap()
            })
            .collect();
        app.hub.seed::<ProjectsList>(HostKey::Local, &(), list);
    }

    #[test]
    fn the_tab_shows_the_chosen_conversation_or_this_computers_newest() {
        let synced_newest = conversation(Tool::Codex, 1, Some("MacBook Air"));
        let newest = conversation(Tool::Claude, 5, None);
        let older = conversation(Tool::Codex, 60, None);
        let list = vec![synced_newest.clone(), newest.clone(), older.clone()];
        let id = |s: Option<&SessionInfo>| s.map(|s| s.session.id);
        assert_eq!(
            id(pick(&list, None, None)),
            Some(newest.session.id),
            "another computer's record is never the default"
        );
        assert_eq!(id(pick(&list, Some(older.session.id), None)), Some(older.session.id));
        assert_eq!(id(pick(&list, Some(synced_newest.session.id), None)), Some(synced_newest.session.id));
        let gone = uuid::Uuid::new_v4();
        assert_eq!(
            id(pick(&list, Some(gone), None)),
            Some(newest.session.id),
            "a conversation that is gone falls back"
        );
        let started = conversation(Tool::Claude, 0, None);
        assert_eq!(
            id(pick(&list, Some(started.session.id), Some(&started))),
            Some(started.session.id),
            "a conversation just started shows before the list has it"
        );
        assert_eq!(
            id(pick(std::slice::from_ref(&synced_newest), None, None)),
            None,
            "only other computers' records: nothing runs here"
        );
        assert_eq!(id(pick(&[], None, None)), None);
    }

    #[test]
    fn a_new_conversation_takes_over_only_from_this_computer() {
        let here = conversation(Tool::Claude, 5, None);
        let synced = conversation(Tool::Claude, 5, Some("MacBook Air"));
        assert_eq!(inherit_from(Some(&here)), Some(here.session.id));
        assert_eq!(inherit_from(Some(&synced)), None);
        assert_eq!(inherit_from(None), None);
    }

    #[test]
    fn only_listed_conversations_are_the_assistant() {
        let ctx = egui::Context::default();
        let mut app = App::offline(&ctx);
        let assistant = conversation(Tool::Claude, 5, None);
        let (project, id) = (assistant.session.project_id, assistant.session.id);
        seed(&mut app, vec![assistant.clone()]);
        assert_eq!(identify(&mut app, HostKey::Local, project, id), Some(true));
        let worker = uuid::Uuid::new_v4();
        assert_eq!(identify(&mut app, HostKey::Local, project, worker), Some(false), "a worker is not listed");
    }

    #[test]
    fn whether_a_session_is_the_assistant_is_unknown_only_until_the_list_or_its_project_says() {
        let ctx = egui::Context::default();
        let mut app = App::offline(&ctx);
        let (ordinary, system, unknown) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let session = uuid::Uuid::new_v4();
        assert_eq!(identify(&mut app, HostKey::Local, ordinary, session), None, "nothing is loaded yet");
        let remote = HostKey::Device(uuid::Uuid::new_v4());
        assert_eq!(identify(&mut app, remote, ordinary, session), Some(false), "another device has no assistant here");
        seed_projects(&mut app, &[(ordinary, ProjectKind::Normal), (system, ProjectKind::Assistant)]);
        assert_eq!(identify(&mut app, HostKey::Local, ordinary, session), Some(false), "an ordinary project's session");
        assert_eq!(identify(&mut app, HostKey::Local, system, session), None, "the assistant's project needs the list");
        assert_eq!(identify(&mut app, HostKey::Local, unknown, session), None);
        seed(&mut app, Vec::new());
        assert_eq!(identify(&mut app, HostKey::Local, system, session), Some(false));
    }
}
