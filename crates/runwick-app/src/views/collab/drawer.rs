//! S05 작업자 drawer: a worker in the right panel, beside the conversation that gave it work, which
//! stays usable. Tabs lead to the other workers of the same conversation; below them the worker's
//! dialogue, its screen or its result. Read-only until `직접 대화` (then automatic instructions wait,
//! violet).

use super::{attention_words, look_live, overview, requests_of, result, split_ask};
use crate::App;
use crate::client::HostKey;
use crate::icons;
use crate::shell::{data, widgets};
use crate::state::{Page, PanelDetail, PanelTarget, TabKind, WorkerFace};
use crate::theme::{self, Seg, Tone, c, font, icon, medium, size};
use egui::{Align, Color32, CornerRadius, Layout, Margin, Rect, RichText, Sense, Stroke, UiBuilder, Vec2, pos2};
use runwick_core::api::activity::RequestIndex;
use runwick_core::api::collab::{CollabDirect, CollabGet, CollabList, Direct, ReqStatus, Request, RequestQuery};
use runwick_core::api::projects::ById;
use runwick_core::api::sessions::{Phase, SessionId, SessionInfo, SessionsTakeInput};
use std::collections::HashSet;
use uuid::Uuid;

#[derive(Default)]
pub struct State {
    /// The conversation on screen and the workers it had when last looked at.
    watched: Option<((HostKey, SessionId), HashSet<SessionId>)>,
    /// Conversations whose drawer the person closed: it does not open by itself again.
    dismissed: HashSet<(HostKey, SessionId)>,
    /// The worker whose terminal gets the keyboard and the input when it is drawn next.
    grab: Option<Grab>,
}

struct Grab {
    key: (HostKey, SessionId),
    focused: bool,
    /// Also take the input of the run from another window.
    input: bool,
}

/// Show a worker. Without a `face`: its result once it has finished, else its dialogue.
pub fn open(app: &mut App, host: HostKey, session: SessionId, face: Option<WorkerFace>) {
    app.ui.show_worker(PanelDetail::Worker { host, session, face }, Some(PanelTarget { host, session }));
}

/// Take the input of a worker and talk to it in the drawer.
pub fn direct(app: &mut App, host: HostKey, worker: SessionId) {
    let face = match app.ui.panel().and_then(|p| p.current()).map(|f| &f.detail) {
        Some(PanelDetail::Worker { host: h, session, face: Some(face) }) if (*h, *session) == (host, worker) => *face,
        _ => WorkerFace::Talk,
    };
    open(app, host, worker, Some(face));
    app.hub.call::<CollabDirect>(host, Direct { worker_id: worker, on: true }, move |app, res| {
        if let Err(e) = res {
            app.toast_error(&e.message);
        } else if in_center(app, host, worker) {
            // The drawer only looks then.
            if let Some(ws) = app.ui.selected_ws {
                app.ui.open_tab(ws, TabKind::Terminal { host, session: worker });
            }
            crate::terminal::focus(app, host, worker);
        } else {
            app.feat.collab.drawer.grab = Some(Grab { key: (host, worker), focused: false, input: true });
        }
    });
}

/// Give the worker's terminal `id`, drawn this frame, the keyboard, and take the input of its run
/// as soon as this window is attached to it (the host refuses it before).
fn grab(app: &mut App, ui: &egui::Ui, key: (HostKey, SessionId), id: egui::Id) {
    let Some(grab) = app.feat.collab.drawer.grab.as_mut().filter(|g| g.key == key) else { return };
    if !std::mem::replace(&mut grab.focused, true) {
        ui.memory_mut(|m| m.request_focus(id));
    }
    if !grab.input {
        app.feat.collab.drawer.grab = None;
    } else if crate::terminal::takes_input(app, key.0, key.1) {
        app.feat.collab.drawer.grab = None;
        app.hub.call::<SessionsTakeInput>(key.0, ById { id: key.1 }, |app, res| {
            if let Err(e) = res {
                app.toast_error(&format!("입력권을 가져오지 못했어요: {}", e.message));
            }
        });
    }
}

/// A press in `drawer` that no field of it took.
fn pressed(ui: &egui::Ui, drawer: Rect) -> bool {
    let ctx = ui.ctx();
    let Some(pos) = ctx.input(|i| i.pointer.any_click().then(|| i.pointer.interact_pos()).flatten()) else {
        return false;
    };
    let focused = ctx.memory(|m| m.focused()).and_then(|id| ctx.read_response(id));
    drawer.contains(pos)
        && ctx.layer_id_at(pos).is_none_or(|l| l == ui.layer_id())
        && !focused.is_some_and(|r| r.rect.contains(pos))
}

/// The right panel closes: a drawer closed by the person stays closed for this conversation.
pub fn closing(app: &mut App) {
    app.feat.collab.drawer.grab = None;
    if app.ui.shows_worker()
        && let Some(key) = app.ui.focused_session()
    {
        app.feat.collab.drawer.dismissed.insert(key);
    }
}

/// Open the drawer when the conversation on screen gives work away and `room` is left beside it.
/// The keyboard stays where it is.
pub fn watch(app: &mut App, room: bool) {
    let Some(key) = app.ui.focused_session().filter(|_| app.ui.page == Page::Work) else { return };
    let Some(list) = data::all_sessions(app, key.0).data else { return };
    let now: HashSet<_> = workers_of(&list, key.1).map(|s| s.session.id).collect();
    let before = app.feat.collab.drawer.watched.replace((key, now.clone()));
    let Some((_, before)) = before.filter(|(k, _)| *k == key) else { return };
    let Some(new) = now.difference(&before).max() else { return };
    if room && app.ui.right.is_none() && !app.feat.collab.drawer.dismissed.contains(&key) {
        open(app, key.0, *new, None);
        crate::shell::open_panel_quietly(app);
    }
}

fn workers_of(list: &[SessionInfo], parent: SessionId) -> impl Iterator<Item = &SessionInfo> {
    list.iter().filter(move |s| s.session.parent_id == Some(parent) && !s.session.archived)
}

/// The face to start with: what a worker answered matters more than how it got there.
fn first_face(host: HostKey, worker: SessionId, latest: Option<&Request>) -> PanelDetail {
    match latest.filter(|r| matches!(r.status, ReqStatus::Done | ReqStatus::Failed)) {
        Some(r) => PanelDetail::Result { host, request: r.id },
        None => PanelDetail::Worker { host, session: worker, face: Some(WorkerFace::Talk) },
    }
}

/// A visible pane of the center already shows this session, and only one view may take its keys.
fn in_center(app: &App, host: HostKey, session: SessionId) -> bool {
    let Some(set) = app.ui.selected_ws.and_then(|ws| app.ui.tabset(&ws)) else { return false };
    let kind = TabKind::Terminal { host, session };
    set.panes().iter().any(|(_, tab)| set.tabs.iter().any(|t| t.id == *tab && t.kind == kind))
}

pub fn show_result(app: &mut App, ui: &mut egui::Ui, host: HostKey, request: Uuid) {
    let worker = app.hub.query::<CollabGet>(host, &ById { id: request }).data.map(|v| v.request.worker_id);
    match worker {
        Some(worker) => draw(app, ui, host, worker, PanelDetail::Result { host, request }),
        // Says that it loads, or why it cannot.
        None => result::show_panel(app, ui, host, request),
    }
}

pub fn show(app: &mut App, ui: &mut egui::Ui, host: HostKey, worker: SessionId, face: Option<WorkerFace>) {
    draw(app, ui, host, worker, PanelDetail::Worker { host, session: worker, face });
}

enum Act {
    Go(PanelDetail, Option<SessionId>),
    Direct,
    Release,
    Tab,
    Stop,
}

fn draw(app: &mut App, ui: &mut egui::Ui, host: HostKey, worker: SessionId, mut detail: PanelDetail) {
    let sessions = data::all_sessions(app, host);
    let found = sessions.data.as_ref().and_then(|l| l.iter().find(|s| s.session.id == worker)).cloned();
    let (Some(info), Some(list)) = (found, sessions.data) else {
        let text = match sessions.error {
            Some(e) => e.message,
            None if app.hub.state(host).is_connected() => "작업자를 찾는 중이거나 기록이 없어졌어요".into(),
            None => "작업자를 불러오는 중…".into(),
        };
        return widgets::empty_note(ui, &text);
    };
    let parent = info.session.parent_id;
    let requests = match parent {
        Some(p) => requests_of(app, host, p),
        None => app
            .hub
            .query::<CollabList>(host, &RequestQuery { worker_id: Some(worker), activity: true, ..Default::default() }),
    };
    let index = RequestIndex::new(requests.data.as_deref().map(Vec::as_slice).unwrap_or_default());
    let latest = index.request(worker);
    if matches!(detail, PanelDetail::Worker { face: None, .. }) {
        if requests.data.is_none() && requests.error.is_none() {
            return widgets::empty_note(ui, "작업자를 불러오는 중…");
        }
        detail = first_face(host, worker, latest);
        app.ui.show_worker(detail.clone(), Some(PanelTarget { host, session: worker }));
    }
    let direct = overview(app, host).data.is_some_and(|o| o.direct_workers.contains(&worker));
    let live = data::live_of(app, host, &info);
    let alive = live.as_ref().is_some_and(|l| matches!(l.phase, Phase::Running | Phase::Starting));
    let center = in_center(app, host, worker);
    let mut acts = Vec::new();
    let drawer = ui.available_rect_before_wrap();

    if let Some(parent) = parent {
        let mut others: Vec<_> = workers_of(&list, parent).filter(|s| s.session.id != worker).chain([&info]).collect();
        others.sort_by_key(|s| (s.session.created_at, s.session.id));
        tabs(app, ui, host, worker, &others, &index, &mut acts);
        split_ask::show(app, ui, host, parent);
    }
    head(ui, &info, latest, direct, alive, center, live.as_ref(), &detail, &mut acts);
    let asks = live.as_ref().and_then(attention_words).filter(|_| alive && !direct && !center);
    if let Some(words) = asks {
        strip(ui, Tone::Attention.bg(), Tone::Attention.fg(), icons::HAND, words, Some("직접 답하기"), || {
            acts.push(Act::Direct)
        });
    }
    if direct {
        let waiting = requests.data.iter().flat_map(|l| l.iter());
        let waiting = waiting.filter(|r| r.worker_id == worker && r.status == ReqStatus::Queued).count();
        let text = match waiting {
            0 => "직접 대화 중 · 자동 지시는 다시 맡길 때까지 기다려요".to_string(),
            n => format!("직접 대화 중 · 자동 지시 {n}건이 다시 맡길 때까지 기다려요"),
        };
        strip(ui, c::VIOLET_BG, c::VIOLET, icons::KEYBOARD, &text, Some("다시 맡기기"), || {
            acts.push(Act::Release)
        });
    }
    if center && !matches!(detail, PanelDetail::Result { .. }) {
        strip(ui, c::ROW, c::TEXT_2, icons::EYE, "가운데 탭에 열려 있어 여기서는 보기만 해요", None, || {});
    }

    let writes = direct && alive && !center;
    let rest = ui.available_rect_before_wrap();
    if rest.is_positive() {
        let mut body = ui.new_child(
            UiBuilder::new().max_rect(rest).id_salt(("drawer", worker)).layout(Layout::top_down(Align::Min)),
        );
        body.set_clip_rect(rest.intersect(ui.clip_rect()));
        match &detail {
            PanelDetail::Result { request, .. } => result::show_panel(app, &mut body, host, *request),
            detail => {
                let talk = !matches!(detail, PanelDetail::Worker { face: Some(WorkerFace::Screen), .. });
                let input = crate::views::conversation::show_worker(app, &mut body, host, &info, talk, writes);
                if let Some(id) = input {
                    grab(app, ui, (host, worker), id);
                }
            }
        }
    }
    // Without this the center would take the keyboard while the drawer still says `직접 대화 중`.
    let pending = app.feat.collab.drawer.grab.as_ref().is_some_and(|g| g.key == (host, worker));
    if writes && !pending && pressed(ui, drawer) {
        app.feat.collab.drawer.grab = Some(Grab { key: (host, worker), focused: false, input: false });
    }
    for act in acts {
        match act {
            Act::Go(detail, target) => {
                if target != Some(worker) {
                    app.feat.collab.drawer.grab = None;
                }
                app.ui.show_worker(detail, target.map(|session| PanelTarget { host, session }));
            }
            Act::Direct => self::direct(app, host, worker),
            Act::Release => {
                app.feat.collab.drawer.grab = None;
                app.hub.send::<CollabDirect>(host, Direct { worker_id: worker, on: false });
            }
            Act::Tab => super::open_in_tab(app, host, worker),
            Act::Stop => app.shell.modal.ask_stop(host, worker),
        }
    }
}

/// One tab for each worker of the conversation: how it is doing and what it was given.
fn tabs(
    app: &mut App,
    ui: &mut egui::Ui,
    host: HostKey,
    shown: SessionId,
    workers: &[&SessionInfo],
    index: &RequestIndex<'_>,
    acts: &mut Vec<Act>,
) {
    const HEIGHT: f32 = 34.0;
    let row = Rect::from_min_size(ui.cursor().min, Vec2::new(ui.available_width(), HEIGHT));
    ui.painter().rect_filled(row, 0.0, c::NAV);
    ui.painter().hline(row.x_range(), row.bottom() - 0.5, Stroke::new(1.0, c::LINE));
    ui.allocate_rect(row, Sense::hover());
    let mut line = ui.new_child(UiBuilder::new().max_rect(row.shrink2(Vec2::new(8.0, 3.0))).id_salt("worker-tabs"));
    egui::ScrollArea::horizontal()
        .id_salt("worker-tabs")
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
        .show(&mut line, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                for w in workers {
                    let id = w.session.id;
                    let on = id == shown;
                    let latest = index.request(id);
                    let title = latest.map_or(w.session.title.as_str(), |r| r.title.as_str());
                    let live = data::live_of(app, host, w);
                    let (state, tone) = super::panel::worker_status(latest.map(|r| r.status), live.as_ref());
                    let f = if on { medium(12.5) } else { font(12.5) };
                    let width = (widgets::text_width(ui, title, f.clone()) + 30.0).clamp(60.0, 180.0);
                    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 28.0), Sense::click());
                    resp.widget_info(|| {
                        egui::WidgetInfo::selected(egui::Role::Tab, true, on, format!("{title} · {state}"))
                    });
                    if on || resp.hovered() {
                        ui.painter().rect_filled(rect, CornerRadius::same(6), if on { c::CONTROL } else { c::ROW });
                    }
                    widgets::tone_dot(ui, pos2(rect.left() + 11.0, rect.center().y), tone, tone == Tone::Running);
                    let text = Rect::from_min_max(pos2(rect.left() + 21.0, rect.top()), rect.max - Vec2::new(8.0, 0.0));
                    widgets::paint_clipped(ui, text, title, f, if on { c::TEXT_STRONG } else { c::TEXT_2 }, true);
                    theme::focus_ring(ui, &resp, CornerRadius::same(6));
                    crate::terminal::verify::target(&format!("worker:{title}"), rect);
                    if resp.on_hover_text(format!("{title}\n{state}")).clicked() && !on {
                        acts.push(Act::Go(PanelDetail::Worker { host, session: id, face: None }, Some(id)));
                    }
                }
            });
        });
}

#[allow(clippy::too_many_arguments)]
fn head(
    ui: &mut egui::Ui,
    info: &SessionInfo,
    latest: Option<&Request>,
    direct: bool,
    alive: bool,
    center: bool,
    live: Option<&runwick_core::api::sessions::SessionLive>,
    detail: &PanelDetail,
    acts: &mut Vec<Act>,
) {
    let s = &info.session;
    let (state, tone) = match latest {
        Some(r) => {
            let look = look_live(r, direct, live);
            (look.label, look.tone)
        }
        None => {
            let st = data::status(s, live);
            (st.label, st.tone)
        }
    };
    egui::Frame::new().inner_margin(Margin::symmetric(12, 8)).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 6.0;
        ui.horizontal(|ui| {
            theme::tool_badge(ui, s.tool, 20.0, c::CONTROL);
            ui.label(RichText::new(state).font(medium(12.0)).color(tone.fg()));
            theme::truncated(ui, s.role.as_deref().unwrap_or(s.tool.label()), font(12.0), c::TEXT_3);
        });
        ui.horizontal(|ui| {
            let host = match detail {
                PanelDetail::Result { host, .. } | PanelDetail::Worker { host, .. } => *host,
                _ => return,
            };
            let selected = match detail {
                PanelDetail::Result { .. } => 2,
                PanelDetail::Worker { face: Some(WorkerFace::Screen), .. } => 1,
                _ => 0,
            };
            let mut faces = vec![Seg::text("대화"), Seg::text("화면")];
            if latest.is_some() {
                faces.push(Seg::text("결과"));
            }
            let face = |face| PanelDetail::Worker { host, session: s.id, face: Some(face) };
            let picked = theme::segmented(ui, &faces, selected, 26.0).filter(|i| *i != selected);
            match (picked, latest) {
                (Some(0), _) => acts.push(Act::Go(face(WorkerFace::Talk), Some(s.id))),
                (Some(1), _) => acts.push(Act::Go(face(WorkerFace::Screen), Some(s.id))),
                (Some(_), Some(r)) => acts.push(Act::Go(PanelDetail::Result { host, request: r.id }, Some(s.id))),
                _ => {}
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let more = widgets::icon_btn(ui, icons::ELLIPSIS, "더 보기", 28.0, 28.0, 14.0);
                egui::Popup::menu(&more).show(|ui| {
                    if widgets::menu_item(ui, icons::EXTERNAL_LINK, "탭으로 열기").clicked() {
                        acts.push(Act::Tab);
                    }
                    if alive && widgets::menu_item_danger(ui, icons::CIRCLE_STOP, "멈추기…").clicked() {
                        acts.push(Act::Stop);
                    }
                });
                if direct {
                    return;
                }
                let button = egui::Button::new(RichText::new("직접 대화").font(medium(12.5)).color(c::ON_EMBER))
                    .fill(c::EMBER)
                    .min_size(Vec2::new(0.0, 28.0))
                    .corner_radius(CornerRadius::same(size::RADIUS_SM));
                let button = ui.add_enabled(alive && !center, button);
                crate::terminal::verify::target("worker:direct", button.rect);
                let why = if center {
                    "가운데 탭에서 바로 입력할 수 있어요"
                } else {
                    "실행이 끝나 직접 대화할 수 없어요"
                };
                let button = button
                    .on_hover_text("입력권을 가져와 이 작업자와 직접 대화해요. 그동안 자동 지시는 기다려요")
                    .on_disabled_hover_text(why);
                if button.clicked() {
                    acts.push(Act::Direct);
                }
            });
        });
    });
}

/// One line across the drawer that says something about the worker, with at most one button.
fn strip(
    ui: &mut egui::Ui,
    bg: Color32,
    fg: Color32,
    glyph: &str,
    text: &str,
    button: Option<&str>,
    pressed: impl FnOnce(),
) {
    egui::Frame::new().fill(bg).inner_margin(Margin::symmetric(12, 5)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let line = Vec2::new(ui.available_width(), 26.0);
        ui.allocate_ui_with_layout(line, Layout::right_to_left(Align::Center), |ui| {
            if let Some(label) = button {
                let resp = theme::secondary_button(ui, label);
                crate::terminal::verify::target(label, resp.rect);
                if resp.clicked() {
                    pressed();
                }
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.label(icon(glyph, 13.0, fg));
                theme::truncated(ui, text, font(12.0), fg).on_hover_text(text);
            });
        });
    });
}

#[cfg(test)]
#[path = "drawer_tests.rs"]
mod tests;
