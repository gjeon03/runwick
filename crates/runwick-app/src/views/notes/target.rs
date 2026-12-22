use crate::App;
use crate::client::HostKey;
use crate::state::{TabId, TabKind, WsKey};
use crate::views::assistant::chat;
use runwick_core::api::sessions::{Phase, RunIdentity, SessionId};
use std::time::{Duration, Instant};

#[derive(Clone)]
pub(super) struct Target {
    ws: WsKey,
    tab: TabId,
    host: HostKey,
    session: SessionId,
    run: RunIdentity,
    pub label: String,
}

pub(super) struct Pending {
    target: Target,
    text: String,
    since: Instant,
}

#[derive(Clone, Copy)]
struct Candidate {
    tab: TabId,
    running: bool,
    allowed: bool,
}

fn pick(focused: Option<TabId>, history: &[TabId], candidates: &[Candidate]) -> Option<TabId> {
    let chosen = focused
        .and_then(|id| candidates.iter().find(|c| c.tab == id && c.running))
        .or_else(|| history.iter().find_map(|id| candidates.iter().find(|c| c.tab == *id && c.running)))?;
    chosen.allowed.then_some(chosen.tab)
}

pub(super) fn track(app: &mut App) {
    let Some(ws) = app.ui.selected_ws else { return };
    let Some(tab) = app.ui.focused_tab() else { return };
    if let TabKind::Terminal { host, session } = tab.kind
        && crate::terminal::live(app, host, session).is_some_and(|l| l.phase == Phase::Running)
    {
        let tab = tab.id;
        let history = app.feat.notes.last_terminal.entry(ws).or_default();
        history.retain(|id| *id != tab);
        history.insert(0, tab);
    }
}

pub(super) fn resolve(app: &mut App, text: &str) -> Option<Target> {
    if app.feat.notes.pending_send.is_some() {
        return None;
    }
    let ws = app.ui.selected_ws?;
    let set = app.ui.tabset(&ws)?.clone();
    let terminals: Vec<_> = set
        .tabs
        .iter()
        .filter_map(|tab| {
            if let TabKind::Terminal { host, session } = tab.kind { Some((tab.id, host, session)) } else { None }
        })
        .collect();
    let mut candidates = Vec::new();
    let mut tools = std::collections::BTreeMap::new();
    for (tab, host, session) in &terminals {
        let sessions = crate::shell::data::all_sessions(app, *host).data;
        let info = sessions.as_ref().and_then(|ss| ss.iter().find(|s| s.session.id == *session));
        let live = crate::terminal::live(app, *host, *session).or_else(|| info.and_then(|s| s.live.clone()));
        tools.insert(*tab, (info.map(|s| s.session.tool.label()).unwrap_or("CLI"), live.as_ref().and_then(|l| l.run)));
        candidates.push(Candidate {
            tab: *tab,
            running: live.as_ref().is_some_and(|l| l.phase == Phase::Running),
            allowed: chat::runs(app, *host, *session)
                || live.as_ref().is_some_and(|l| crate::terminal::note_target_allowed(app, *host, l, text)),
        });
    }
    let history = app.feat.notes.last_terminal.get(&ws).map(Vec::as_slice).unwrap_or_default();
    let tab = pick(set.focused_tab(), history, &candidates)?;
    let (_, host, session) = terminals.iter().find(|(id, _, _)| *id == tab).copied()?;
    let location = set
        .panes()
        .iter()
        .position(|(_, id)| *id == tab)
        .map(|i| format!("{}번 칸", i + 1))
        .unwrap_or_else(|| "최근 CLI 탭".into());
    let (tool, run) = tools[&tab];
    Some(Target { ws, tab, host, session, run: run?, label: format!("{tool} · {location}에 붙여 넣기") })
}

fn focus(app: &mut App, ctx: &egui::Context, target: &Target) {
    app.ui.tabset_mut(&target.ws).select_tab(target.tab);
    ctx.memory_mut(|m| {
        if let Some(id) = m.focused() {
            m.surrender_focus(id);
        }
    });
    crate::terminal::focus(app, target.host, target.session);
    ctx.request_repaint();
}

/// A chat gets the note into its box, and the person sends it.
fn into_chat(app: &mut App, ctx: &egui::Context, target: &Target, text: &str) -> bool {
    if !chat::runs(app, target.host, target.session) {
        return false;
    }
    app.ui.set_conversation((target.host, target.session), true);
    chat::insert(app, target.session, text);
    focus(app, ctx, target);
    true
}

pub(super) fn send(app: &mut App, ctx: &egui::Context, target: Target, text: &str) {
    if into_chat(app, ctx, &target, text) {
        return;
    }
    if crate::terminal::can_paste_note(app, target.host, target.session, target.run, text) {
        if crate::terminal::paste_note(app, target.host, target.session, target.run, text) {
            focus(app, ctx, &target);
        } else {
            app.toast_error("CLI에 붙여 넣지 못했어요. 노트 내용은 그대로 있어요");
        }
    } else {
        focus(app, ctx, &target);
        app.feat.notes.pending_send = Some(Pending { target, text: text.into(), since: Instant::now() });
    }
}

pub(super) fn finish_pending(app: &mut App, ctx: &egui::Context) {
    let Some(pending) = app.feat.notes.pending_send.take() else { return };
    let t = &pending.target;
    if app.ui.selected_ws != Some(t.ws) || app.ui.focused_tab().is_none_or(|tab| tab.id != t.tab) {
        app.toast_info("CLI 붙여넣기를 취소했어요. 노트 내용은 그대로 있어요");
    } else if crate::terminal::live(app, t.host, t.session).is_some_and(|l| l.run != Some(t.run)) {
        app.toast_info("CLI 실행이 바뀌어 붙여넣기를 취소했어요. 노트 내용은 그대로 있어요");
    } else if crate::terminal::can_paste_note(app, t.host, t.session, t.run, &pending.text) {
        if crate::terminal::paste_note(app, t.host, t.session, t.run, &pending.text) {
            focus(app, ctx, t);
        } else {
            app.toast_error("CLI에 붙여 넣지 못했어요. 노트 내용은 그대로 있어요");
        }
    } else if pending.since.elapsed() >= Duration::from_secs(5) {
        app.toast_info("CLI에 붙여 넣지 못했어요. 연결과 입력 권한을 확인해 주세요");
    } else {
        app.feat.notes.pending_send = Some(pending);
        ctx.request_repaint_after(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn chooses_focused_then_last_including_hidden_tabs_without_routing_around_denial() {
        let candidates =
            [Candidate { tab: 1, running: true, allowed: true }, Candidate { tab: 2, running: true, allowed: true }];
        assert_eq!(pick(Some(1), &[2], &candidates), Some(1));
        assert_eq!(pick(Some(3), &[2], &candidates), Some(2));
        assert_eq!(pick(Some(3), &[], &candidates), None);
        let denied = [Candidate { allowed: false, ..candidates[0] }, candidates[1]];
        assert_eq!(pick(Some(1), &[2], &denied), None);
        let ended = [Candidate { running: false, ..candidates[0] }, candidates[1]];
        assert_eq!(pick(Some(1), &[1, 2], &ended), Some(2));
    }

    #[test]
    fn a_note_goes_into_the_box_of_a_chat() {
        use crate::views::assistant::chat::tests::{draft, open};
        use runwick_core::api::chat::{Mode, Turn};
        let ctx = egui::Context::default();
        let mut app = App::offline(&ctx);
        let ws = WsKey { host: HostKey::Local, id: uuid::Uuid::new_v4() };
        let session = uuid::Uuid::new_v4();
        let tab = app.ui.open_tab(ws, TabKind::Terminal { host: ws.host, session });
        let run = RunIdentity { instance: uuid::Uuid::new_v4(), seq: 1 };
        let target = || Target { ws, tab, host: ws.host, session, run, label: String::new() };
        open(&mut app, session, Mode::Chat, true, Turn::Working, vec![]);
        app.hub.pump();
        send(&mut app, &ctx, target(), "note");
        send(&mut app, &ctx, target(), "more");
        assert_eq!(draft(&app, session), "note\nmore");
        assert!(app.ui.shows_conversation((ws.host, session)));
        assert!(app.feat.notes.pending_send.is_none() && app.hub.pump().1.is_empty(), "the person sends it");
    }
}
