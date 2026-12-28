//! 모아 보기: sessions of different projects on one screen, as tabs and splits like the screen of
//! one project. It is one more tab set ([`WsKey::GATHER`]) that belongs to no workspace. Being in it
//! changes nothing about a session: closing a tab here never stops or hides one.

use super::{actions, data, modal, panes, tabs, widgets};
use crate::App;
use crate::client::HostKey;
use crate::icons;
use crate::state::{Modal, Page, Tab, TabKind, WsKey};
use crate::theme::{self, c, font, medium, ty};
use egui::{Key, Modifiers, Pos2, Rect, RichText, Vec2};
use runwick_core::api::projects::ProjectId;
use runwick_core::api::sessions::{SessionId, SessionInfo, Tool};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

const SET: WsKey = WsKey::GATHER;
/// A longer project name is cut on tabs, so the session's title stays readable.
const PROJECT_CHARS: usize = 12;

#[derive(Default)]
pub struct State {
    search: String,
    selected: usize,
    focus: bool,
    /// The rows in the order they first had: none moves under the pointer while the dialog is open.
    order: Vec<(HostKey, SessionId)>,
    /// The dialog was opened for this pane; otherwise what is chosen becomes a tab.
    target: Option<panes::Target>,
    /// Sessions of several hosts in one map, and the lists it was made of.
    merged: (Vec<Arc<Vec<SessionInfo>>>, Arc<tabs::SessionMap>),
}

pub fn open(app: &mut App) {
    app.ui.gathering = true;
    app.ui.page = Page::Work;
    app.shell.sidebar.flyout = false;
}

fn terminal(host: HostKey, session: SessionId) -> TabKind {
    TabKind::Terminal { host, session }
}

pub fn has(app: &App, host: HostKey, session: SessionId) -> bool {
    app.ui.tabset(&SET).is_some_and(|s| s.tabs.iter().any(|t| t.kind == terminal(host, session)))
}

/// Add a session. Away from 모아 보기 nothing on screen changes.
pub fn add(app: &mut App, host: HostKey, session: SessionId) {
    put(app, host, session);
    if !app.ui.gathering {
        app.toast_info("모아 보기에 추가했어요");
    }
}

fn put(app: &mut App, host: HostKey, session: SessionId) {
    if app.ui.gathering {
        app.ui.open_tab(SET, terminal(host, session));
    } else {
        app.ui.ensure_tab(SET, terminal(host, session));
        app.ui.tabset_mut(&SET).repair();
    }
}

pub fn remove(app: &mut App, host: HostKey, session: SessionId) {
    let kind = terminal(host, session);
    if let Some(id) = app.ui.tabset(&SET).and_then(|s| s.tabs.iter().find(|t| t.kind == kind)).map(|t| t.id) {
        app.ui.close_tab(&SET, id);
    }
}

/// `모아 보기에 추가` or `모아 보기에서 빼기` in a session's menu.
pub fn menu_item(ui: &mut egui::Ui, inside: bool) -> bool {
    let label = if inside { "모아 보기에서 빼기" } else { "모아 보기에 추가" };
    widgets::menu_item(ui, icons::LAYERS, label).clicked()
}

pub fn toggle(app: &mut App, host: HostKey, session: SessionId) {
    if has(app, host, session) {
        remove(app, host, session);
    } else {
        add(app, host, session);
    }
}

/// The workspace of a session shown in the tab set `set`.
pub fn home(app: &mut App, set: WsKey, host: HostKey, session: SessionId) -> Option<WsKey> {
    if set != SET {
        return Some(set);
    }
    let list = data::all_sessions(app, host).data?;
    let info = list.iter().find(|s| s.session.id == session)?;
    Some(WsKey { host, id: info.session.workspace_id })
}

/// Drop sessions that were archived or are gone, and tabs of projects and spaces that were hidden
/// or removed (their own tabs go too). A host that cannot be asked keeps its tabs.
pub fn sync(app: &mut App) {
    let assistant = crate::views::assistant::kept_out(app, SET).unwrap_or_default();
    let shown = spaces_shown(app);
    let hidden = |ws: WsKey| shown.as_ref().is_some_and(|s| !s.contains(&ws));
    let mut gone = Vec::new();
    for host in hosts_shown(app) {
        let q = data::all_sessions(app, host);
        let Some(list) = q.data.filter(|_| q.error.is_none()) else { continue };
        let live: BTreeMap<_, _> =
            list.iter().filter(|s| !s.session.archived).map(|s| (s.session.id, s.session.workspace_id)).collect();
        let set = app.ui.tabset(&SET).into_iter().flat_map(|s| s.tabs.iter());
        gone.extend(set.filter_map(|t| match t.kind {
            TabKind::Terminal { host: h, session } if h == host => {
                let keep = live.get(&session).is_some_and(|id| !hidden(WsKey { host, id: *id }))
                    || app.shell.center.is_fresh(session);
                (!keep || (host == HostKey::Local && assistant.contains(&session))).then_some(t.id)
            }
            _ => None,
        }));
    }
    let set = app.ui.tabset(&SET).into_iter().flat_map(|s| s.tabs.iter());
    gone.extend(set.filter_map(|t| match &t.kind {
        TabKind::Doc { ws, path } if hidden(*ws) && !crate::views::docs::is_dirty(app, *ws, path) => Some(t.id),
        TabKind::Merge { ws } if hidden(*ws) => Some(t.id),
        _ => None,
    }));
    for id in gone {
        app.ui.close_tab(&SET, id);
    }
}

/// The spaces of the projects in the sidebar, once both lists are known.
fn spaces_shown(app: &mut App) -> Option<BTreeSet<WsKey>> {
    let (projects, spaces) = (data::projects(app), data::workspaces(app));
    if projects.error.is_some() || spaces.error.is_some() {
        return None;
    }
    let (projects, spaces) = (projects.data?, spaces.data?);
    let live: BTreeSet<_> = data::visible_projects(&projects).map(|p| p.id).collect();
    Some(spaces.iter().filter(|w| live.contains(&w.project_id)).map(data::ws_key).collect())
}

fn hosts_shown(app: &App) -> BTreeSet<HostKey> {
    let tabs = app.ui.tabset(&SET).into_iter().flat_map(|s| s.tabs.iter());
    tabs.filter_map(|t| if let TabKind::Terminal { host, .. } = t.kind { Some(host) } else { None }).collect()
}

/// While 모아 보기 is on screen the selected workspace is the one of its focused pane: files, notes,
/// the title bar and a new session belong to it.
pub fn follow(app: &mut App) {
    if !app.ui.gathering {
        return;
    }
    let Some(kind) = app.ui.focused_tab().map(|t| t.kind.clone()) else { return };
    let (project, ws) = match (space_of(app, &kind), project_only(app, &kind)) {
        (Some(ws), _) => {
            let Some((project, _)) = project_of(app, ws) else { return };
            (project, ws)
        }
        // A note or a timeline: any space of its project will do.
        (None, Some(project)) if app.ui.selected_project != Some(project) => {
            let Some(list) = data::workspaces(app).data else { return };
            let Some(w) = super::layout::best_workspace(&list, project) else { return };
            (project, data::ws_key(w))
        }
        _ => return,
    };
    app.ui.selected_ws = Some(ws);
    app.ui.selected_project = Some(project);
}

/// The workspace a tab here belongs to.
fn space_of(app: &mut App, kind: &TabKind) -> Option<WsKey> {
    match *kind {
        TabKind::Terminal { host, session } => home(app, SET, host, session),
        TabKind::Doc { ws, .. } | TabKind::Merge { ws } => Some(ws),
        _ => None,
    }
}

/// The project of a tab that belongs to no single workspace.
fn project_only(app: &App, kind: &TabKind) -> Option<ProjectId> {
    match kind {
        TabKind::Timeline { project } => *project,
        TabKind::Note { id } => app.feat.notes.entries.get(id)?.base.project_id,
        _ => None,
    }
}

/// The project of a workspace, if it is in the sidebar.
fn project_of(app: &mut App, ws: WsKey) -> Option<(ProjectId, String)> {
    let id = data::find_ws(&data::workspaces(app).data?, &ws)?.project_id;
    let projects = data::projects(app).data?;
    data::visible_projects(&projects).find(|p| p.id == id).map(|p| (p.id, p.name.clone()))
}

/// A session started from 모아 보기 stays here, and is a tab of its project too.
pub(crate) fn started(app: &mut App, ws: WsKey, session: SessionId, target: Option<panes::Target>) {
    app.shell.center.note_opened(session);
    let kind = terminal(ws.host, session);
    // Without a tab set the first visit of the workspace opens all its sessions.
    if app.ui.tabset(&ws).is_some() {
        app.ui.ensure_tab(ws, kind.clone());
        app.ui.tabset_mut(&ws).repair();
    }
    let id = app.ui.ensure_tab(SET, kind);
    match target {
        Some(target) if !panes::place_tab(app, SET, id, target) => app.toast_info("시작한 CLI는 탭 막대에 있어요"),
        Some(_) => {}
        None => app.ui.tabset_mut(&SET).select_tab(id),
    }
}

pub(super) fn session_map(app: &mut App) -> Arc<tabs::SessionMap> {
    let hosts = hosts_shown(app);
    let lists: Vec<_> = hosts.into_iter().filter_map(|h| data::all_sessions(app, h).data).collect();
    let (from, map) = &mut app.shell.gather.merged;
    let same = from.len() == lists.len() && from.iter().zip(&lists).all(|(a, b)| Arc::ptr_eq(a, b));
    if !same {
        let all = match lists.as_slice() {
            [one] => Arc::clone(one),
            many => Arc::new(many.iter().flat_map(|l| l.iter().cloned()).collect()),
        };
        tabs::SessionMap::update(map, all);
        *from = lists;
    }
    Arc::clone(map)
}

/// Say which project a tab belongs to, and how many workers its session has.
pub(super) fn label(app: &mut App, tab: &Tab, look: &mut tabs::TabLook) {
    if let TabKind::Terminal { host, session } = tab.kind {
        look.close_tip = "모아 보기에서 빼기 (⌘W) — 실행은 계속돼요";
        let list = data::all_sessions(app, host).data;
        let workers = |s: &&SessionInfo| s.session.parent_id == Some(session) && !s.session.archived;
        look.workers = list.iter().flat_map(|l| l.iter()).filter(workers).count();
    }
    let name = match space_of(app, &tab.kind) {
        Some(ws) => project_of(app, ws).map(|(_, name)| name),
        None => project_only(app, &tab.kind).and_then(|id| {
            let projects = data::projects(app).data?;
            data::project_of(&projects, id).map(|p| p.name.clone())
        }),
    };
    if let Some(name) = name {
        look.title = format!("{} · {}", short(&name), look.title);
        look.tip = format!("{name}\n{}", look.tip);
    }
}

fn short(name: &str) -> String {
    if name.chars().count() <= PROJECT_CHARS {
        return name.into();
    }
    name.chars().take(PROJECT_CHARS - 1).chain(['…']).collect()
}

/// The screen before anything was added.
pub fn show_empty(app: &mut App, ui: &mut egui::Ui) {
    let room = ui.available_height();
    ui.vertical_centered(|ui| {
        ui.add_space(room * 0.34);
        ui.label(RichText::new("여러 프로젝트의 세션을 한 화면에서 봐요").font(medium(16.0)).color(c::text_strong()));
        ui.add_space(4.0);
        ui.label(
            RichText::new("세션을 고르면 탭으로 열려요. 탭으로 바꿔 보거나 화면을 나눠서 함께 볼 수 있어요.")
                .font(font(ty::BODY))
                .color(c::text_2()),
        );
        ui.add_space(12.0);
        let pick = widgets::pill_button(ui, Some(icons::PLUS), "세션 고르기", 30.0, c::control());
        crate::terminal::verify::target("gather:choose", pick.rect);
        if pick.clicked() {
            choose(app, None);
        }
    });
}

/// Open the dialog that lists the sessions of every project.
pub(crate) fn choose(app: &mut App, target: Option<panes::Target>) {
    let st = &mut app.shell.gather;
    (st.search, st.selected, st.focus, st.target) = (String::new(), 0, true, target);
    st.order.clear();
    app.ui.modal = Some(Modal::Gather);
}

struct Choice {
    host: HostKey,
    session: SessionId,
    tool: Tool,
    title: String,
    place: String,
    status: data::Status,
    inside: bool,
}

/// Sessions to choose from: running ones first, then the most recently used. For a pane only those
/// that are not here yet; the others are offered as tabs.
fn choices(app: &mut App) -> Vec<Choice> {
    let mut hosts = vec![HostKey::Local];
    hosts.extend(crate::remote::devices(app).iter().map(|d| HostKey::Device(d.id)));
    let search = app.shell.gather.search.trim().to_lowercase();
    let (Some(projects), Some(spaces)) = (data::projects(app).data, data::workspaces(app).data) else {
        return Vec::new();
    };
    let splitting = app.shell.gather.target.is_some();
    let mut found = Vec::new();
    for host in hosts {
        let list = data::all_sessions(app, host).data;
        for s in list.iter().flat_map(|l| l.iter()) {
            let s_ = &s.session;
            let inside = has(app, host, s_.id);
            if s_.archived || s_.parent_id.is_some() || s_.origin_device.is_some() || (inside && splitting) {
                continue;
            }
            let Some(w) = data::find_ws(&spaces, &WsKey { host, id: s_.workspace_id }) else { continue };
            let Some(p) = data::visible_projects(&projects).find(|p| p.id == w.project_id) else { continue };
            let place = format!("{} · {}", p.name, w.name);
            if !search.is_empty() && !format!("{place} {}", s_.title).to_lowercase().contains(&search) {
                continue;
            }
            let live = data::live_of(app, host, s);
            let status = data::status(s_, live.as_ref());
            let choice = Choice { host, session: s_.id, tool: s_.tool, title: s_.title.clone(), place, status, inside };
            found.push((data::last_activity(s_, live.as_ref()), choice));
        }
    }
    let order = &mut app.shell.gather.order;
    let known: HashMap<_, _> = order.iter().enumerate().map(|(i, k)| (*k, i)).collect();
    let place = |c: &Choice| known.get(&(c.host, c.session)).copied().unwrap_or(known.len());
    found.sort_by_key(|(at, c)| (place(c), std::cmp::Reverse((c.status.alive, *at))));
    order.extend(found.iter().map(|(_, c)| (c.host, c.session)).filter(|k| !known.contains_key(k)));
    found.into_iter().map(|(_, c)| c).collect()
}

/// Draw the dialog; false when it should close. It stays open while tabs are added.
pub fn show_dialog(app: &mut App, ctx: &egui::Context) -> bool {
    let composing = app.shell.keys.composing;
    let (down, up, enter) = if composing {
        (false, false, false)
    } else {
        ctx.input_mut(|i| {
            let mut take = |key| i.consume_key(Modifiers::NONE, key);
            (take(Key::ArrowDown), take(Key::ArrowUp), take(Key::Enter))
        })
    };
    let list = choices(app);
    let target = app.shell.gather.target;
    let last = list.len().saturating_sub(1);
    let st = &mut app.shell.gather;
    st.selected = match (down, up) {
        (true, _) => (st.selected + 1).min(last),
        (_, true) => st.selected.saturating_sub(1),
        _ => st.selected.min(last),
    };
    let selected = st.selected;
    let focus = std::mem::take(&mut st.focus);
    let mut chosen = enter.then_some(selected);
    let (mut done, mut new) = (false, false);
    let ((), close) = modal::dialog(ctx, "gather", 460.0, |ui| {
        let about = match target {
            Some(target) => target.description(),
            None => "체크한 세션이 모아 보기에 탭으로 열려요. 원래 프로젝트의 화면은 그대로예요.",
        };
        modal::dialog_title(ui, "세션 고르기", Some(about));
        let id = ui.scope_id().with("gather-search");
        let field = theme::search_field(ui, &mut app.shell.gather.search, "세션이나 프로젝트 검색", id, 32.0);
        if focus {
            field.request_focus();
        }
        if field.changed() {
            app.shell.gather.selected = 0;
        }
        // Searching does not change the height: the dialog would move under the pointer.
        let rows = app.shell.gather.order.len() as f32 * 45.0;
        let height = rows.min(ctx.content_rect().height() - 260.0).clamp(90.0, 380.0);
        egui::ScrollArea::vertical().id_salt("gather-list").max_height(height).auto_shrink([false, false]).show(
            ui,
            |ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                for (i, choice) in list.iter().enumerate() {
                    let resp = choice_row(ui, choice, i == selected);
                    if (up || down) && i == selected {
                        resp.scroll_to_me(None);
                    }
                    if resp.clicked() {
                        chosen = Some(i);
                    }
                }
                if list.is_empty() {
                    let searching = !app.shell.gather.search.trim().is_empty();
                    widgets::empty_note(ui, if searching { "찾는 세션이 없어요" } else { "고를 세션이 없어요" });
                }
            },
        );
        ui.horizontal(|ui| {
            if target.is_none() && app.ui.selected_ws.is_some() && theme::secondary_button(ui, "새 CLI 세션…").clicked()
            {
                new = true;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                done = theme::secondary_button(ui, if target.is_some() { "취소" } else { "완료" }).clicked();
            });
        });
    });
    if new {
        actions::new_session(app);
        return false;
    }
    if let Some(choice) = chosen.and_then(|i| list.get(i)) {
        if let Some(target) = target {
            panes::place_kind(app, SET, terminal(choice.host, choice.session), target);
            return false;
        }
        let (host, session) = (choice.host, choice.session);
        if choice.inside { remove(app, host, session) } else { put(app, host, session) }
    }
    !done && (composing || !close)
}

fn choice_row(ui: &mut egui::Ui, choice: &Choice, selected: bool) -> egui::Response {
    let resp = widgets::row(ui, 44.0, selected, &format!("{} {}", choice.place, choice.title));
    if choice.inside {
        let at = Pos2::new(resp.rect.right() - 16.0, resp.rect.center().y);
        ui.painter().text(at, egui::Align2::CENTER_CENTER, icons::CHECK, theme::icon_font(14.0), c::ember());
    }
    let r = resp.rect;
    let badge = Rect::from_min_size(Pos2::new(r.left() + 8.0, r.top() + 12.0), Vec2::splat(20.0));
    theme::paint_tool_badge(ui.painter(), badge, choice.tool, c::control());
    let line = |y: f32| Rect::from_min_size(Pos2::new(badge.right() + 8.0, y), Vec2::new(r.width() - 64.0, 18.0));
    widgets::paint_clipped(ui, line(r.top() + 5.0), &choice.title, font(13.0), c::text_strong(), true);
    let meta = format!("{} · {}", choice.place, choice.status.label);
    widgets::paint_clipped(ui, line(r.top() + 23.0), &meta, font(11.5), c::text_3(), true);
    crate::terminal::verify::target(&format!("pick:{} {}", choice.place, choice.title), r);
    resp
}

#[cfg(test)]
mod tests;
