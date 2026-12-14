//! What the assistant is told about the window: the project, workspace and session the person
//! looks at in the CENTER. The assistant's own conversation is never reported, and while the
//! assistant tab has the keyboard the last center focus stays (the center did not change).

use crate::App;
use crate::client::HostKey;
use crate::shell::layout;
use runwick_core::api::assistant::{AssistantFocus, Focus};

/// What was last sent to the host, so a request goes out only when something changed.
#[derive(Default)]
pub struct Reporter {
    sent: Option<Focus>,
    window_focused: bool,
}

impl Reporter {
    /// The focus to send now, if it differs from what the host was last told. Nothing is sent
    /// for "nowhere" before anything was reported.
    fn next(&mut self, now: Focus) -> Option<Focus> {
        if self.sent.as_ref() == Some(&now) || (self.sent.is_none() && now == Focus::default()) {
            return None;
        }
        self.sent = Some(now.clone());
        Some(now)
    }

    /// The host may hold another window's focus, or forgot ours: tell it again.
    pub(super) fn forget(&mut self) {
        self.sent = None;
    }
}

/// Where the center is now. `None` when it cannot be told yet, or when it is not this
/// computer's (the assistant works on this computer's host only): the last report stays.
fn current(app: &mut App) -> Option<Focus> {
    let ws = app.ui.selected_ws.filter(|ws| ws.host == HostKey::Local)?;
    let project = app.ui.selected_project?;
    let session = match app.ui.focused_session() {
        Some((HostKey::Local, session)) => match super::identify(app, HostKey::Local, project, session) {
            Some(true) => None,
            Some(false) => Some(session),
            None => return None,
        },
        _ => None,
    };
    Some(Focus { project_id: Some(project), workspace_id: Some(ws.id), session_id: session })
}

/// Every frame: tell the host where the person looks when that changed.
pub fn report(app: &mut App) {
    if !layout::is_restored(app) || !app.hub.state(HostKey::Local).is_connected() {
        return;
    }
    let Some(now) = current(app) else { return };
    if let Some(focus) = app.feat.assistant.focus_report.next(now) {
        app.hub.call::<AssistantFocus>(HostKey::Local, focus, |_, _| {});
    }
}

/// A window that gains focus is the one the person looks at: it reports again, because the host
/// keeps the last focus any window sent.
pub fn track_window(app: &mut App, ctx: &egui::Context) {
    let focused = ctx.input(|i| i.viewport().focused).unwrap_or(true);
    let reporter = &mut app.feat.assistant.focus_report;
    if focused && !reporter.window_focused {
        reporter.forget();
    }
    reporter.window_focused = focused;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{RightPanel, TabKind, WsKey};
    use crate::views::assistant::tests::{conversation, seed, seed_projects};
    use runwick_core::api::projects::ProjectKind;
    use runwick_core::api::sessions::Tool;

    fn focus(session: Option<uuid::Uuid>) -> Focus {
        Focus { project_id: Some(uuid::Uuid::nil()), workspace_id: Some(uuid::Uuid::nil()), session_id: session }
    }

    #[test]
    fn focus_is_sent_only_when_it_changes() {
        let mut r = Reporter::default();
        assert_eq!(r.next(Focus::default()), None, "nowhere is not news");
        let a = focus(None);
        assert_eq!(r.next(a.clone()), Some(a.clone()));
        assert_eq!(r.next(a.clone()), None, "the same place is not sent again");
        let b = focus(Some(uuid::Uuid::new_v4()));
        assert_eq!(r.next(b.clone()), Some(b.clone()));
        assert_eq!(r.next(b), None);
        assert_eq!(r.next(Focus::default()), Some(Focus::default()), "leaving everything is sent once");
    }

    #[test]
    fn focus_is_sent_again_after_a_reconnect() {
        let ctx = egui::Context::default();
        let mut app = App::offline(&ctx);
        let a = focus(None);
        fn reporter(app: &mut App) -> &mut Reporter {
            &mut app.feat.assistant.focus_report
        }
        assert_eq!(reporter(&mut app).next(a.clone()), Some(a.clone()));
        assert_eq!(reporter(&mut app).next(a.clone()), None);
        // Another computer's connection coming up changes nothing.
        let device = HostKey::Device(uuid::Uuid::new_v4());
        crate::views::assistant::on_event(&mut app, device, crate::client::EVENT_CONN_READY, &serde_json::Value::Null);
        assert_eq!(reporter(&mut app).next(a.clone()), None);
        // This computer's host (re)connected: it may not know the focus any more.
        crate::views::assistant::on_event(
            &mut app,
            HostKey::Local,
            crate::client::EVENT_CONN_READY,
            &serde_json::Value::Null,
        );
        assert_eq!(reporter(&mut app).next(a.clone()), Some(a), "the same place is told again");
    }

    /// One frame of the shell's assistant hook, with the window focused or not.
    fn frame(app: &mut App, ctx: &egui::Context, focused: bool) {
        let mut input = egui::RawInput::default();
        input.viewports.entry(egui::ViewportId::ROOT).or_default().focused = Some(focused);
        let mut output = ctx.run_ui(input, |_| crate::views::assistant::frame(app, ctx));
        output.textures_delta.clear();
    }

    #[test]
    fn focus_is_sent_again_when_the_window_gains_focus() {
        let ctx = egui::Context::default();
        let mut app = App::offline(&ctx);
        let a = focus(None);
        frame(&mut app, &ctx, true);
        assert_eq!(app.feat.assistant.focus_report.next(a.clone()), Some(a.clone()));
        frame(&mut app, &ctx, true);
        assert_eq!(app.feat.assistant.focus_report.next(a.clone()), None, "staying focused tells nothing new");
        frame(&mut app, &ctx, false);
        assert_eq!(app.feat.assistant.focus_report.next(a.clone()), None, "a background window keeps its report");
        frame(&mut app, &ctx, true);
        assert_eq!(app.feat.assistant.focus_report.next(a.clone()), Some(a), "gaining focus tells again");
    }

    /// A window with a workspace selected, one center terminal tab focused, and the assistant list.
    fn window(app: &mut App) -> (WsKey, uuid::Uuid, runwick_core::api::sessions::SessionInfo) {
        let assistant = conversation(Tool::Claude, 5, None);
        let ordinary = uuid::Uuid::new_v4();
        seed_projects(app, &[(ordinary, ProjectKind::Normal), (assistant.session.project_id, ProjectKind::Assistant)]);
        seed(app, vec![assistant.clone()]);
        let ws = WsKey { host: HostKey::Local, id: uuid::Uuid::new_v4() };
        app.ui.selected_project = Some(ordinary);
        app.ui.selected_ws = Some(ws);
        (ws, ordinary, assistant)
    }

    #[test]
    fn the_assistant_itself_is_never_reported() {
        let ctx = egui::Context::default();
        let mut app = App::offline(&ctx);
        let (ws, project, assistant) = window(&mut app);
        let work = uuid::Uuid::new_v4();
        app.ui.open_tab(ws, TabKind::Terminal { host: HostKey::Local, session: work });
        let want = Focus { project_id: Some(project), workspace_id: Some(ws.id), session_id: Some(work) };
        assert_eq!(current(&mut app), Some(want.clone()));

        // The assistant tab has the keyboard: the center did not change, so neither does the report.
        app.ui.show_panel_root(RightPanel::Assistant, None);
        app.ui.assistant_session = Some(assistant.session.id);
        assert_eq!(current(&mut app), Some(want));

        // A stale center tab of an assistant conversation is not reported as the place either.
        app.ui.open_tab(ws, TabKind::Terminal { host: HostKey::Local, session: assistant.session.id });
        let got = current(&mut app).expect("known");
        assert_ne!(got.session_id, Some(assistant.session.id));
    }

    #[test]
    fn a_session_in_another_computers_workspace_is_not_reported() {
        let ctx = egui::Context::default();
        let mut app = App::offline(&ctx);
        app.ui.selected_project = Some(uuid::Uuid::new_v4());
        app.ui.selected_ws = Some(WsKey { host: HostKey::Device(uuid::Uuid::new_v4()), id: uuid::Uuid::new_v4() });
        assert_eq!(current(&mut app), None);
    }
}
