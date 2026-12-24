//! Terminal sessions in the app: a client-side terminal per shown session, fed by the host's
//! output frames, drawn cell by cell, with keyboard/IME/mouse input going back to the host.
//!
//! - `model`: the client terminal state (never answers queries; the host does)
//! - `view`: attach and re-attach, size, input and drawing of one session
//! - `render` / `boxdraw`: painting; `input`: key, paste and mouse encoding
//! - `find`: "화면에서 찾기" (Cmd+F in a focused terminal)
//! - `ask`: confirmations for a program's clipboard write and for multi-line pastes
//! - `banner`: session states (starting, ended, record only, start error, reconnecting,
//!   input held elsewhere)
//!
//! A session is attached the first time it is shown and again after a reconnect; it is
//! detached after it has not been shown for a while (the last screen stays until it is shown
//! again and replaced by a fresh snapshot).

mod ask;
mod banner;
mod boxdraw;
mod find;
mod input;
pub(crate) use input::order_ime_keys;
mod model;
mod render;
mod resize;
#[cfg(any(debug_assertions, feature = "verify-hooks"))]
pub mod verify;
/// Release builds: no scripted input (see `hook_env!`); the observation points do nothing.
#[cfg(not(any(debug_assertions, feature = "verify-hooks")))]
pub mod verify {
    pub fn record(_kind: &str, _value: &str) -> bool {
        false
    }
    pub fn target(_label: &str, _rect: egui::Rect) {}
    pub fn keep_alive() {}
    pub fn requested() -> bool {
        false
    }
}
mod view;

use crate::App;
use crate::client::{EVENT_CONN_LOST, EVENT_CONN_READY, HostKey};
use runwick_core::api::projects::ById;
use runwick_core::api::sessions::{
    EVENT_LIVE, RunIdentity, SessionId, SessionInfo, SessionLive, SessionsDetach, SessionsView, View as ViewParams,
};
use serde_json::Value;
use std::collections::HashMap;
use std::time::Duration;
use view::{Mode, View};

/// Detach sessions that have not been shown for this long (the host keeps running them).
const DETACH_AFTER: Duration = Duration::from_secs(60);
/// Drop the local copy of a session not shown for this long.
const FORGET_AFTER: Duration = Duration::from_secs(15 * 60);

#[derive(Default)]
pub struct Terminals {
    views: HashMap<(HostKey, SessionId), View>,
    /// Newest `session.live` per session (from events and attach answers).
    live: HashMap<(HostKey, SessionId), SessionLive>,
    /// Per session: whether its program may write the clipboard (asked once, kept while the
    /// app runs).
    clipboard: HashMap<(HostKey, SessionId), bool>,
    ctx: Option<egui::Context>,
}

pub fn on_event(app: &mut App, host: HostKey, topic: &str, data: &Value) {
    if topic == EVENT_LIVE {
        if let Ok(live) = serde_json::from_value::<SessionLive>(data.clone()) {
            let key = (host, live.id);
            let me = app.hub.state(host).info().map(|i| i.client_id);
            if let Some(view) = app.terms.views.get_mut(&key)
                && view.attached.is_some()
                && view.snapshot_run != live.run
            {
                // Output belongs to a different process. Only another applied snapshot can enable typing.
                view.lost();
            }
            if let Some(view) = app.terms.views.get(&key)
                && view.attached.is_some()
                && live.input_owner_client != me
            {
                // Someone else sizes the run: show it at its size.
                view.shared.lock().resize(model::GridSize { cols: live.cols, rows: live.rows });
            }
            app.terms.live.insert(key, live);
        }
    } else if topic == EVENT_CONN_LOST || topic == EVENT_CONN_READY {
        app.terms.connection_changed(host);
    }
}

impl Terminals {
    /// Prefer the latest host event over the runtime state in the session list.
    pub fn live_for<'a>(&'a self, host: HostKey, info: &'a SessionInfo) -> Option<&'a SessionLive> {
        self.live.get(&(host, info.session.id)).or(info.live.as_ref())
    }

    /// The connection to `host` dropped or was made again: runtime state seen before may be
    /// stale (a restarted host has no runs), so forget it until fresh events or attach answers
    /// arrive. Views keep their last screen and attach again.
    fn connection_changed(&mut self, host: HostKey) {
        self.live.retain(|(h, _), _| *h != host);
        for ((h, _), view) in self.views.iter_mut() {
            if *h == host {
                view.lost();
            }
        }
    }
}

pub(crate) fn composing(app: &App, host: HostKey, id: SessionId) -> bool {
    app.terms.views.get(&(host, id)).is_some_and(View::composing)
}

/// Draw the existing interactive terminal inside a session view, retaining its keyboard focus ID.
pub fn show_in_rect(
    app: &mut App,
    ui: &mut egui::Ui,
    host: HostKey,
    session: SessionId,
    area: egui::Rect,
    conn_chip: bool,
) {
    let clip = ui.clip_rect();
    ui.set_clip_rect(clip.intersect(area));
    view::show(app, ui, host, session, Mode::Interactive, conn_chip, area);
    ui.set_clip_rect(clip);
}

/// Read-only view of a worker (S05): no input or resizing; the caller labels it. The run keeps its
/// size, so a wide one scrolls sideways and of a high one the lines around its cursor are shown.
pub fn show_readonly(app: &mut App, ui: &mut egui::Ui, host: HostKey, session: SessionId) {
    let area = ui.max_rect();
    let m = render::Metrics::new(ui.ctx());
    let (screen, line) = readonly_screen(app, host, session);
    let grid = screen.map_or(egui::Vec2::ZERO, |s| {
        egui::vec2(f32::from(s.cols) * m.cell.x, f32::from(s.rows) * m.cell.y) + render::PAD * 2.0
    });
    let up = readonly_shift(area.height(), grid.y, line as f32 * m.cell.y + render::PAD.y * 2.0);
    let size = area.size().max(grid);
    egui::ScrollArea::horizontal().id_salt(("readonly", host, session)).auto_shrink([false, false]).show(ui, |ui| {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(size.x, area.height()), egui::Sense::hover());
        let rect = egui::Rect::from_min_size(rect.min - egui::vec2(0.0, up), size);
        view::show(app, ui, host, session, Mode::ReadOnly, true, rect);
    });
}

/// The size of the screen to show, and how many of its lines are in use. An ended run keeps the
/// screen it had; the cursor alone does not tell, a menu may leave it far above its last line.
fn readonly_screen(app: &App, host: HostKey, session: SessionId) -> (Option<model::GridSize>, usize) {
    use alacritty_terminal::grid::Dimensions;
    use alacritty_terminal::index::Line;
    let live = app.terms.live.get(&(host, session)).filter(|l| l.phase == runwick_core::api::sessions::Phase::Running);
    let size = live.map(|l| model::GridSize { cols: l.cols, rows: l.rows });
    let Some(view) = app.terms.views.get(&(host, session)) else { return (size, 0) };
    let shared = view.shared.lock();
    let grid = shared.term.grid();
    let used = (0..grid.screen_lines() as i32).rev().find(|l| !grid[Line(*l)].is_clear());
    let line = used.unwrap_or(0).max(grid.cursor.point.line.0) + 1;
    (size.or_else(|| Some(shared.size())), line as usize)
}

/// How far a screen of `height` moves up in `area`, so that the line at `line` is in view.
fn readonly_shift(area: f32, height: f32, line: f32) -> f32 {
    (line - area).clamp(0.0, (height - area).max(0.0))
}

/// Newest runtime state of a session seen by the terminal views.
/// Some observed session is producing output right now (for the title bar's working pulse).
pub fn any_busy(app: &App) -> bool {
    app.terms.live.values().any(|l| l.busy && l.phase == runwick_core::api::sessions::Phase::Running)
}

pub fn live(app: &App, host: HostKey, session: SessionId) -> Option<SessionLive> {
    app.terms.live.get(&(host, session)).cloned()
}

/// Live state for the snapshot this interactive terminal received on the current connection.
pub fn attached_live(app: &App, host: HostKey, session: SessionId) -> Option<&SessionLive> {
    let view = app.terms.views.get(&(host, session))?;
    let conn = app.hub.conn(host)?;
    let live = app.terms.live.get(&(host, session))?;
    (conn.state().is_connected() && view.shows_snapshot(conn.generation(), live.run)).then_some(live)
}

/// The interactive attach of this session is made on the current connection.
pub fn takes_input(app: &App, host: HostKey, session: SessionId) -> bool {
    app.terms.views.get(&(host, session)).is_some_and(|v| v.attached.is_some() && v.attached_interactive)
}

pub(crate) fn input_update_needed(app: &App, host: HostKey, session: SessionId) -> bool {
    app.terms.views.get(&(host, session)).is_some_and(|v| v.legacy_host)
}

/// Give keyboard focus to a session's terminal, or to the box of its chat, the next time it is drawn.
pub fn focus(app: &mut App, host: HostKey, session: SessionId) {
    if let Some(v) = app.terms.views.get_mut(&(host, session)) {
        v.want_focus = true;
    }
    if host == HostKey::Local {
        crate::views::assistant::chat::focus(app, session);
    }
}

/// Another pane is in use: a wish for the keyboard that was not met by now is over, or this
/// terminal would take it the next time nothing has it.
pub(crate) fn unfocus(app: &mut App, host: HostKey, session: SessionId) {
    if let Some(v) = app.terms.views.get_mut(&(host, session)) {
        v.want_focus = false;
    }
}

/// The terminal that has keyboard focus (shortcuts like Cmd+F belong to it then).
pub fn focused_session(app: &App) -> Option<(HostKey, SessionId)> {
    app.terms.views.iter().find(|(_, v)| v.has_focus).map(|(k, _)| *k)
}

/// Columns and rows of a terminal drawn in an area of `size` points.
pub fn grid_for(ctx: &egui::Context, size: egui::Vec2) -> (u16, u16) {
    render::Metrics::new(ctx).grid_for(size)
}

/// Padding and eight terminal rows, used to bound split pane height.
pub(crate) fn minimum_height(ctx: &egui::Context) -> f32 {
    render::PAD.y * 2.0 + render::Metrics::new(ctx).cell.y * 8.0
}

/// Where an interactive terminal was last drawn (verification runs click there).
pub fn last_area(app: &App) -> Option<egui::Rect> {
    app.terms.views.values().filter(|v| v.area.is_some()).max_by_key(|v| v.last_frame).and_then(|v| v.area)
}

/// Once per frame, before the UI runs (called from `App::logic`): report which sessions the
/// previous frame showed, detach long-hidden sessions and forget very old ones. Also keeps a
/// verification script moving while the window is covered ([`verify::keep_alive`]).
pub fn end_frame(app: &mut App) {
    verify::keep_alive();
    let Some(ctx) = app.terms.ctx.clone() else { return };
    let frame = ctx.cumulative_pass_nr();
    let window_focused = ctx.input(|i| i.focused);
    let mut detach = Vec::new();
    let mut forget = Vec::new();
    let mut viewing = Vec::new();
    for (key, view) in app.terms.views.iter_mut() {
        // Shown in this or the previous frame (a split pane may be drawn after this one).
        let shown = view.last_frame + 1 >= frame;
        let is_viewing = shown && window_focused && view.attached.is_some();
        if view.attached.is_some() && view.viewing_sent != Some(is_viewing) {
            view.viewing_sent = Some(is_viewing);
            viewing.push((*key, is_viewing));
        }
        if !shown {
            view.has_focus = false;
            let hidden = view.last_shown.elapsed();
            if view.attached.is_some() && hidden > DETACH_AFTER {
                view.lost();
                detach.push(*key);
            } else if view.attached.is_none() && hidden > FORGET_AFTER {
                forget.push(*key);
            }
        }
    }
    for ((host, id), v) in viewing {
        app.hub.call::<SessionsView>(host, ViewParams { id, viewing: v }, |_, _| {});
    }
    for (host, id) in detach {
        if let Some(conn) = app.hub.conn(host) {
            conn.remove_output_sink(id);
        }
        app.hub.call::<SessionsDetach>(host, ById { id }, |_, _| {});
    }
    for key in forget {
        app.terms.views.remove(&key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use model::GridSize;

    fn live(id: SessionId) -> SessionLive {
        serde_json::from_value(serde_json::json!({
            "id": id, "phase": "running", "busy": true, "attention": null, "last_output_at": null,
            "cols": 80, "rows": 24, "pid": 42, "input_owner": null, "unread": false
        }))
        .unwrap()
    }

    #[test]
    fn a_high_screen_shows_the_lines_around_its_cursor() {
        assert_eq!(readonly_shift(400.0, 300.0, 280.0), 0.0, "it fits");
        assert_eq!(readonly_shift(400.0, 900.0, 120.0), 0.0, "at the top");
        assert_eq!(readonly_shift(400.0, 900.0, 600.0), 200.0);
        assert_eq!(readonly_shift(400.0, 900.0, 990.0), 500.0, "never past the end");
    }

    /// A menu may leave the cursor far above its last line, and an ended run keeps its last screen.
    #[test]
    fn all_lines_in_use_of_a_live_and_of_an_ended_screen_are_shown() {
        use runwick_core::api::sessions::Phase;
        let id = uuid::Uuid::new_v4();
        let mut app = App::offline(&egui::Context::default());
        let size = GridSize { cols: 120, rows: 60 };
        let view = View::new(size);
        let text = format!("{}\x1b[2;1H", "line\r\n".repeat(50));
        view.shared.lock().feed(text.as_bytes());
        app.terms.views.insert((HostKey::Local, id), view);
        for phase in [Phase::Running, Phase::Exited] {
            app.terms.live.insert((HostKey::Local, id), SessionLive { phase, cols: 120, rows: 60, ..live(id) });
            let (shown, line) = readonly_screen(&app, HostKey::Local, id);
            assert_eq!((shown, line), (Some(size), 50), "{phase:?}");
        }
    }

    #[test]
    fn a_connection_change_forgets_that_hosts_runtime_state_only() {
        let (a, b) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let device = HostKey::Device(uuid::Uuid::new_v4());
        let mut t = Terminals::default();
        t.live.insert((HostKey::Local, a), live(a));
        t.live.insert((device, b), live(b));
        let mut v = View::new(GridSize { cols: 80, rows: 24 });
        v.attached = Some(3);
        t.views.insert((HostKey::Local, a), v);

        t.connection_changed(HostKey::Local);

        assert!(!t.live.contains_key(&(HostKey::Local, a)), "stale live state would shadow the session list");
        assert!(t.live.contains_key(&(device, b)), "other hosts keep theirs");
        let view = &t.views[&(HostKey::Local, a)];
        assert_eq!(view.attached, None, "the view attaches again on the new connection");
    }
}

pub(crate) fn input_permitted(connected: bool, interactive: bool, me: Option<u64>, owner: Option<u64>) -> bool {
    interactive && connected && (owner.is_none() || owner == me)
}

/// Target discovery may precede reattaching a hidden terminal; sending rechecks everything.
pub(crate) fn note_target_allowed(app: &App, host: HostKey, live: &SessionLive, text: &str) -> bool {
    let state = app.hub.state(host);
    input_permitted(state.is_connected(), true, state.info().map(|i| i.client_id), live.input_owner_client)
        && app.terms.views.get(&(host, live.id)).is_none_or(|view| {
            view.attached.is_none()
                || (view.attached_interactive && !input::paste_needs_confirm(text, *view.shared.lock().term.mode()))
        })
}

fn note_paste_bytes(
    app: &App,
    host: HostKey,
    session: SessionId,
    expected: RunIdentity,
    text: &str,
) -> Option<(u64, RunIdentity, Vec<u8>)> {
    let view = app.terms.views.get(&(host, session))?;
    let live = app.terms.live.get(&(host, session))?;
    let (generation, run) = view.input_target(app.hub.conn(host)?.generation(), live.run)?;
    let state = app.hub.state(host);
    if run != expected
        || live.phase != runwick_core::api::sessions::Phase::Running
        || !input_permitted(
            state.is_connected(),
            view.attached_interactive,
            state.info().map(|i| i.client_id),
            live.input_owner_client,
        )
    {
        return None;
    }
    let terminal = view.shared.lock();
    let mode = *terminal.term.mode();
    if input::paste_needs_confirm(text, mode) {
        return None;
    }
    Some((generation, run, input::paste_bytes(text, mode)))
}

pub(crate) fn can_paste_note(app: &App, host: HostKey, session: SessionId, expected: RunIdentity, text: &str) -> bool {
    note_paste_bytes(app, host, session, expected, text).is_some()
}

/// Check and encode under one mode snapshot, without adding a submit key.
pub(crate) fn paste_note(app: &mut App, host: HostKey, session: SessionId, expected: RunIdentity, text: &str) -> bool {
    let Some((generation, run, bytes)) = note_paste_bytes(app, host, session, expected, text) else { return false };
    let Some(conn) = app.hub.conn(host) else { return false };
    if !conn.send_input(generation, session, run, &bytes) {
        return false;
    }
    verify::record("sent", &String::from_utf8_lossy(&bytes));
    true
}

#[cfg(test)]
mod note_input_tests {
    use super::*;
    #[test]
    fn note_paste_uses_the_same_input_owner_and_readonly_gate() {
        assert!(input_permitted(true, true, Some(1), None));
        assert!(input_permitted(true, true, Some(1), Some(1)));
        assert!(!input_permitted(true, true, Some(1), Some(2)));
        assert!(!input_permitted(true, false, Some(1), None));
        assert!(!input_permitted(false, true, Some(1), None));
    }
    #[test]
    fn note_paste_never_appends_enter_and_multiline_requires_brackets() {
        use alacritty_terminal::term::TermMode;
        let mode = TermMode::BRACKETED_PASTE;
        assert_eq!(input::paste_bytes("첫 줄\n다음 줄", mode), "\u{1b}[200~첫 줄\n다음 줄\u{1b}[201~".as_bytes());
        assert!(input::paste_needs_confirm("첫 줄\n다음 줄", TermMode::empty()));
        assert_eq!(input::paste_bytes("한 줄", TermMode::empty()), "한 줄".as_bytes());
    }
}
