//! The assistant's tab in the right panel (docs/assistant.md §4.3): the CLI conversation that
//! operates Runwick for the person, the same whichever project is shown. `⌘J`, the top bar button
//! and the palette's `비서 열기` open and close it; a session that is the assistant opens here
//! instead of in a center tab, from wherever it is opened.
//!
//! Who the assistant is comes only from `assistant.get`: a worker in the assistant's folder is not
//! it. Nothing starts by itself: only `비서 시작` and `새 대화` start a conversation, and a
//! conversation that is not running offers the terminal's own restart and resume controls.

mod panel;

pub use panel::{card_area, show};

use crate::App;
use crate::client::{HostKey, Query};
use crate::state::{Page, RightPanel};
use runwick_core::api::assistant::{AssistantGet, AssistantStart, AssistantState, StartAssistant};
use runwick_core::api::sessions::{SessionId, SessionInfo, Tool};

/// Grid for a start before the tab was ever drawn (it records its own before any start button):
/// about the default assistant width.
const FALLBACK_GRID: (u16, u16) = (70, 30);

pub struct State {
    /// The CLI that `비서 시작` and `새 대화` start (Claude Code unless the person picks Codex).
    pub tool: Tool,
    /// A start is in flight, with this CLI.
    pub starting: Option<Tool>,
    /// The `새 대화` choice is open under the head.
    picking: bool,
    /// The conversation just started: shown until `assistant.get` lists it.
    fresh: Option<SessionInfo>,
    /// Give the conversation's terminal keyboard focus when it is next drawn.
    focus: bool,
    /// Terminal grid a new conversation gets in the tab (from the last draw).
    grid: Option<(u16, u16)>,
}

impl Default for State {
    fn default() -> Self {
        Self { tool: Tool::Claude, starting: None, picking: false, fresh: None, focus: false, grid: None }
    }
}

/// `assistant.get`: this computer's assistant conversations and the ones synced from other
/// computers, newest first.
pub fn conversations(app: &mut App) -> Query<AssistantState> {
    app.hub.query::<AssistantGet>(HostKey::Local, &())
}

/// A session of this computer's host is an assistant conversation (`assistant.get` lists it).
/// False while the list is not loaded.
pub fn is_assistant(app: &mut App, session: SessionId) -> bool {
    conversations(app).data.is_some_and(|s| s.conversations.iter().any(|c| c.session.id == session))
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

/// `⌘J`, the top bar button and the palette: close the tab when it shows, open it otherwise.
pub fn toggle(app: &mut App) {
    if app.ui.page == Page::Work && app.ui.right == Some(RightPanel::Assistant) {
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
    let params = StartAssistant { tool, inherit_from, cols, rows };
    app.hub.call::<AssistantStart>(HostKey::Local, params, move |app, res| {
        app.feat.assistant.starting = None;
        match res {
            Ok(info) => {
                app.feat.assistant.picking = false;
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
        seed(&mut app, vec![assistant.clone()]);
        assert!(is_assistant(&mut app, assistant.session.id));
        assert!(!is_assistant(&mut app, uuid::Uuid::new_v4()), "a worker in the assistant's folder is not listed");
    }
}
