//! Center: the selected workspace's tab bar, a notice after switching workspaces, and the
//! focused tab or free split layout. Terminal panes get a session bar underneath.

use super::{data, gather, panes, split_picker, start, tabs, widgets};
use crate::App;
use crate::icons;
use crate::state::{TabKind, WsKey};
use crate::theme::{c, font, size, ty};
use egui::{CornerRadius, Pos2, Rect, Stroke, UiBuilder, Vec2};
use runwick_core::api::sessions::Tool;
use runwick_core::josa;
use std::collections::HashMap;
use std::time::{Duration, Instant};

const NOTICE_FOR: Duration = Duration::from_secs(15);
const FRESH_FOR: Duration = Duration::from_secs(10);

pub struct State {
    /// Center rect of the last frame (focus checks, overlays).
    pub rect: Option<Rect>,
    pub(super) picker: Option<split_picker::Picker>,
    /// A CLI start is in flight.
    pub starting: Option<Tool>,
    pub(super) session_map: std::sync::Arc<tabs::SessionMap>,
    pub revealed_tab: Option<crate::state::TabId>,
    /// Area a new terminal would get, for the initial PTY size.
    term_area: Vec2,
    pub(super) body: Rect,
    pub(super) minimum: Vec2,
    pub resizing: bool,
    pub resize_released: bool,
    pub(super) pane_band_height: f32,
    notice_height: f32,
    ctx: Option<egui::Context>,
    pub(super) focused_tab: Option<(WsKey, crate::state::TabId)>,
    pub(super) focus_content: bool,
    /// Sessions whose tab was just opened; a cached list may not contain them yet.
    fresh: HashMap<uuid::Uuid, Instant>,
    notice: Option<Notice>,
}

struct Notice {
    from: WsKey,
    to: WsKey,
    at: Instant,
}

impl Default for State {
    fn default() -> Self {
        Self {
            rect: None,
            picker: None,
            starting: None,
            session_map: Default::default(),
            revealed_tab: None,
            term_area: Vec2::new(900.0, 560.0),
            body: Rect::from_min_size(Pos2::ZERO, Vec2::new(900.0, 560.0)),
            minimum: Vec2::new(280.0, 240.0),
            resizing: false,
            resize_released: false,
            pane_band_height: 0.0,
            notice_height: 0.0,
            ctx: None,
            focused_tab: None,
            focus_content: false,
            fresh: HashMap::new(),
            notice: None,
        }
    }
}

/// Refresh dimensions before shortcuts, using the same chrome calculation as drawing.
pub(super) fn prepare_panes(app: &mut App, ctx: &egui::Context) {
    let chrome = super::work_geometry(app, ctx);
    let has_tabs = app.ui.current_tabset().is_some_and(|s| !s.tabs.is_empty());
    let mut body = chrome.center;
    body.min.y += if has_tabs { size::TABS } else { 0.0 };
    body.min.y += app.shell.center.notice_height;
    app.shell.center.body = body;
    app.shell.center.ctx = Some(ctx.clone());
    app.shell.center.minimum =
        Vec2::new(280.0, panes::HEADER + size::SESSION_BAR + crate::terminal::minimum_height(ctx));
    app.shell.center.resize_released = false;
    if app.shell.center.resizing && !ctx.input(|i| i.pointer.primary_down()) {
        app.shell.center.resizing = false;
        app.shell.center.resize_released = true;
    }
}

impl State {
    pub(crate) fn picker_open(&self) -> bool {
        self.picker.is_some()
    }

    /// The egui context seen by the center last frame (for actions that run outside a `ui`).
    pub fn ctx(&self) -> Option<egui::Context> {
        self.ctx.clone()
    }

    /// Columns and rows for a new terminal in the current center.
    pub fn terminal_grid(&self) -> (u16, u16) {
        self.grid_for(self.term_area)
    }

    pub(super) fn grid_for(&self, area: Vec2) -> (u16, u16) {
        match &self.ctx {
            Some(ctx) => crate::terminal::grid_for(ctx, area),
            None => (100, 30),
        }
    }

    /// A tab for this session was just opened (keep it while the session list catches up).
    pub fn note_opened(&mut self, session: uuid::Uuid) {
        self.fresh.retain(|_, at| at.elapsed() < FRESH_FOR);
        self.fresh.insert(session, Instant::now());
    }

    pub(super) fn is_fresh(&self, session: uuid::Uuid) -> bool {
        self.fresh.get(&session).is_some_and(|at| at.elapsed() < FRESH_FOR)
    }

    /// Remember a workspace switch so the center can say where the other runs went.
    pub fn note_switch(&mut self, from: Option<WsKey>, to: WsKey) {
        self.notice = from.filter(|f| *f != to).map(|from| Notice { from, to, at: Instant::now() });
    }
}

pub fn show(app: &mut App, ui: &mut egui::Ui) {
    egui::CentralPanel::default().frame(egui::Frame::new().fill(c::TERMINAL)).show(ui, |ui| {
        let rect = ui.max_rect();
        app.shell.center.rect = Some(rect);
        app.shell.center.ctx = Some(ui.ctx().clone());
        let Some(ws) = app.ui.shown() else {
            no_workspace(app, ui);
            return;
        };
        if ws == WsKey::GATHER {
            gather::sync(app);
        } else if !sync_tabs(app, ws) {
            // Which sessions are the assistant is not known yet (only until `assistant.get` answers).
            return;
        }
        // An empty workspace shows only the CLI chooser (S01), without a tab bar.
        let has_tabs = app.ui.tabset(&ws).is_some_and(|s| !s.tabs.is_empty());
        let tabs_h = if has_tabs { size::TABS } else { 0.0 };
        let tabs_rect = Rect::from_min_size(rect.min, Vec2::new(rect.width(), tabs_h));
        if has_tabs {
            ui.scope_builder(UiBuilder::new().max_rect(tabs_rect), |ui| tabs::show(app, ui, ws));
        }
        let mut body = Rect::from_min_max(Pos2::new(rect.left(), tabs_rect.bottom()), rect.max);
        app.shell.center.notice_height = notice(app, ui, body, ws).unwrap_or(0.0);
        body.min.y += app.shell.center.notice_height;
        app.shell.center.body = body;
        // A new terminal always gets the tab bar above it, even when started from the empty state.
        let tabs_missing = size::TABS - tabs_h;
        app.shell.center.term_area = Vec2::new(body.width(), body.height() - tabs_missing - size::SESSION_BAR);
        let set = app.ui.tabset(&ws).cloned().unwrap_or_default();
        let focused = set.focused_tab().map(|id| (ws, id));
        let focus_changed = focused != app.shell.center.focused_tab;
        app.shell.center.focused_tab = focused;
        app.shell.center.focus_content = focus_changed;
        if focus_changed && app.ui.modal.is_none() && !app.ui.palette_open && app.shell.center.picker.is_none() {
            // Do not keep sending keys to the previously focused terminal after tab selection.
            ui.memory_mut(|m| m.request_focus(egui::Id::unique("center-pane-focus")));
        }
        if set.pane_count() == 0 {
            ui.scope_builder(UiBuilder::new().max_rect(body), |ui| match ws {
                WsKey::GATHER => gather::show_empty(app, ui),
                ws => start::show_start(app, ui, ws),
            });
        } else {
            panes::show(app, ui, ws, body);
            let set = app.ui.tabset(&ws).expect("rendered workspace");
            let focused = set.focused_pane;
            let area = if set.zoomed || !set.fits(body, app.shell.center.minimum) {
                body.size() - Vec2::new(0.0, app.shell.center.pane_band_height)
            } else {
                set.geometry(body, app.shell.center.minimum)
                    .panes
                    .into_iter()
                    .find(|(id, _)| Some(*id) == focused)
                    .map_or(body.size(), |(_, rect)| rect.size())
            };
            app.shell.center.term_area =
                area - Vec2::new(0.0, size::SESSION_BAR + if set.pane_count() > 1 { panes::HEADER } else { 0.0 });
        }
    });
}

fn no_workspace(app: &mut App, ui: &mut egui::Ui) {
    let loading = data::projects(app).is_first_load();
    ui.vertical_centered(|ui| {
        ui.add_space(ui.available_height() * 0.38);
        let text =
            if loading { "프로젝트를 불러오는 중…" } else { "왼쪽에서 작업 공간을 고르세요" };
        ui.label(egui::RichText::new(text).font(font(ty::BODY)).color(c::TEXT_3));
    });
}

/// First visit of a workspace: show tabs for its sessions that are not closed. Later, drop
/// terminal tabs whose session no longer exists. An assistant conversation never gets a tab here,
/// whatever put it in (a saved layout, an open, a hand-off): it shows in the right panel. Returns
/// false while it is not known yet which sessions are the assistant: nothing is drawn then.
fn sync_tabs(app: &mut App, ws: WsKey) -> bool {
    let Some(assistant) = crate::views::assistant::kept_out(app, ws) else { return false };
    let is_assistant =
        |kind: &TabKind| matches!(kind, TabKind::Terminal { session, .. } if assistant.contains(session));
    if let Some(set) = app.ui.tabsets.get_mut(&crate::state::ws_storage_key(&ws))
        && set.tabs.iter().any(|t| is_assistant(&t.kind))
    {
        set.tabs.retain(|t| !is_assistant(&t.kind));
        super::layout::fix_active(set);
    }
    let Some(list) = data::sessions_in(app, ws).data else { return true };
    let first_visit = app.ui.tabset(&ws).is_none();
    if first_visit {
        app.ui.tabset_mut(&ws);
        let mut open: Vec<_> = list
            .iter()
            .filter(|s| !s.session.hidden && !s.session.archived && s.session.parent_id.is_none())
            .filter(|s| !assistant.contains(&s.session.id))
            .collect();
        open.sort_by_key(|s| s.session.created_at);
        for s in open {
            app.ui.open_tab(ws, TabKind::Terminal { host: ws.host, session: s.session.id });
        }
        return true;
    }
    let sessions = tabs::SessionMap::update(&mut app.shell.center.session_map, list);
    let center = &app.shell.center;
    let keep = |id: &uuid::Uuid| center.is_fresh(*id) || sessions.get(id).is_some_and(|s| !s.session.archived);
    let set = app.ui.tabsets.entry(crate::state::ws_storage_key(&ws)).or_default();
    let before = set.tabs.len();
    set.tabs.retain(|t| match &t.kind {
        TabKind::Terminal { session, .. } => keep(session),
        _ => true,
    });
    if set.tabs.len() != before {
        super::layout::fix_active(set);
    }
    true
}

fn notice(app: &mut App, ui: &mut egui::Ui, body: Rect, ws: WsKey) -> Option<f32> {
    let n = app.shell.center.notice.as_ref()?;
    if n.to != ws || n.at.elapsed() > NOTICE_FOR {
        if n.to != ws {
            app.shell.center.notice = None;
        }
        return None;
    }
    ui.ctx().request_repaint_after(NOTICE_FOR.saturating_sub(n.at.elapsed()));
    let from = n.from;
    let list = data::workspaces(app).data?;
    let (to_w, from_w) = (data::find_ws(&list, &ws)?, data::find_ws(&list, &from)?);
    if to_w.project_id != from_w.project_id {
        return None;
    }
    let h = 40.0;
    let r = Rect::from_min_size(body.min, Vec2::new(body.width(), h));
    ui.painter().rect_filled(r, CornerRadius::ZERO, c::PANEL);
    ui.painter().hline(r.x_range(), r.bottom() - 0.5, Stroke::new(1.0, c::LINE));
    let mut back = false;
    let mut merge = false;
    let mut dismiss = false;
    let back_label = format!("{} 돌아가기", josa::euro_ro(&space_name(&from_w.name)));
    ui.scope_builder(
        UiBuilder::new()
            .max_rect(r.shrink2(Vec2::new(14.0, 7.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
        |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let right_w = 26.0
                + 8.0
                + widgets::text_width(ui, &back_label, font(ty::SMALL))
                + 40.0
                + if to_w.kind == runwick_core::api::projects::WorkspaceKind::Worktree { 80.0 } else { 0.0 };
            let text_w = (ui.available_width() - right_w).max(80.0);
            ui.allocate_ui(Vec2::new(text_w, 26.0), |ui| {
                let mut job = egui::text::LayoutJob::default();
                let f = font(12.5);
                job.append("파일과 탭이 ", 0.0, egui::TextFormat::simple(f.clone(), c::TEXT_2));
                job.append(&to_w.name, 0.0, egui::TextFormat::simple(f.clone(), c::TEXT_STRONG));
                let to_label = space_name(&to_w.name);
                job.append(
                    &format!(
                        "{}{} 바뀌었어요. {}의 CLI와 문서는 그대로 실행·보존 중입니다.",
                        &to_label[to_w.name.len()..],
                        josa::particle(&to_label, josa::Particle::EuroRo),
                        space_name(&from_w.name)
                    ),
                    0.0,
                    egui::TextFormat::simple(f, c::TEXT_2),
                );
                job.wrap = egui::text::TextWrapping::truncate_at_width(text_w);
                ui.add(egui::Label::new(job).selectable(false));
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if widgets::icon_btn(ui, icons::X, "안내 닫기", 26.0, 26.0, 12.0).clicked() {
                    dismiss = true;
                }
                if to_w.kind == runwick_core::api::projects::WorkspaceKind::Worktree
                    && widgets::pill_button(ui, None, "통합 준비", 26.0, c::CONTROL).clicked()
                {
                    merge = true;
                }
                if widgets::pill_button(ui, Some(icons::ARROW_LEFT), &back_label, 26.0, c::CONTROL).clicked() {
                    back = true;
                }
            });
        },
    );
    let project = from_w.project_id;
    if dismiss {
        app.shell.center.notice = None;
    }
    if merge {
        app.ui.open_tab(ws, TabKind::Merge { ws });
        app.shell.center.notice = None;
    }
    if back {
        super::actions::select_workspace(app, project, from);
        app.shell.center.notice = None;
    }
    Some(h)
}

/// A workspace as a space: "auth-tests 공간", but "기본 공간" stays as it is.
fn space_name(name: &str) -> String {
    if name.ends_with("공간") { name.to_string() } else { format!("{name} 공간") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn space_names_read_naturally() {
        assert_eq!(space_name("auth-tests"), "auth-tests 공간");
        assert_eq!(space_name("기본 공간"), "기본 공간");
        assert_eq!(josa::euro_ro(&space_name("기본 공간")), "기본 공간으로");
        assert_eq!(josa::euro_ro(&space_name("정산테스트")), "정산테스트 공간으로");
    }

    #[test]
    fn the_center_never_shows_an_assistant_conversation() {
        use crate::client::HostKey;
        use crate::views::assistant::tests::{conversation, seed};
        use runwick_core::api::sessions::{SessionQuery, SessionsList};
        let ctx = egui::Context::default();
        let mut app = App::offline(&ctx);
        let assistant = conversation(Tool::Claude, 5, None);
        let mut worker = conversation(Tool::Claude, 1, None);
        (worker.session.project_id, worker.session.workspace_id) =
            (assistant.session.project_id, assistant.session.workspace_id);
        let ws = WsKey { host: HostKey::Local, id: assistant.session.workspace_id };
        let q = SessionQuery { workspace_id: Some(ws.id), include_hidden: true, ..Default::default() };
        app.hub.seed::<SessionsList>(HostKey::Local, &q, vec![assistant.clone(), worker.clone()]);
        let tabs = |app: &App| -> Vec<TabKind> {
            app.ui.tabset(&ws).map(|s| s.tabs.iter().map(|t| t.kind.clone()).collect()).unwrap_or_default()
        };
        let terminal = |s: &runwick_core::api::sessions::SessionInfo| TabKind::Terminal {
            host: HostKey::Local,
            session: s.session.id,
        };
        // The first visit of the assistant's workspace waits until it is known who the assistant is.
        assert!(!sync_tabs(&mut app, ws), "nothing is drawn while it is not known");
        assert!(app.ui.tabset(&ws).is_none(), "the first visit is not used up");
        seed(&mut app, vec![assistant.clone()]);
        assert!(sync_tabs(&mut app, ws));
        assert_eq!(tabs(&app), [terminal(&worker)], "the first visit opens only the worker");
        // A saved layout (or any other path) that holds the conversation loses it before drawing.
        app.ui.open_tab(ws, terminal(&assistant));
        assert!(sync_tabs(&mut app, ws));
        assert_eq!(tabs(&app), [terminal(&worker)]);
        let mut restored: crate::state::UiState =
            serde_json::from_value(serde_json::to_value(&app.ui).unwrap()).unwrap();
        restored.open_tab(ws, terminal(&assistant));
        app.ui = restored;
        assert!(sync_tabs(&mut app, ws));
        assert_eq!(tabs(&app), [terminal(&worker)]);
    }
}
