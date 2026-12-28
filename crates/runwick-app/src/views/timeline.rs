//! Timeline (S09): observed records per day without AI, and the resume card of a project (last work, own memo, remaining items, handover to a new
//! conversation).
//!
//! - `home`: all projects — week grid and day cards
//! - `project`: one project — resume card and its days
//! - `handover`: compose the first message of a new conversation from chosen material

mod handover;
mod home;
mod project;

use super::history::fmt;
use crate::App;
use crate::client::HostKey;
use crate::icons;
use crate::state::{TabId, TabKind, WsKey};
use crate::theme::{c, font, icon_font, mono};
use chrono::NaiveDate;
use egui::{Align2, CornerRadius, Pos2, Rect, Sense, Vec2};
use runwick_core::api::projects::ProjectId;
use runwick_core::api::records::PinId;
use runwick_core::api::timeline::{Event, EventKind, EventLink};
use std::collections::{BTreeSet, HashSet};

#[derive(Default)]
pub struct State {
    /// Pins chosen for the next handover ("인계에 담기" in the pins list).
    pub handover_pins: BTreeSet<PinId>,
    /// Monday of the week shown on the home screen (None: this week).
    week: Option<NaiveDate>,
    /// Day expanded under the grid (None: today).
    day: Option<NaiveDate>,
    /// Kinds hidden by the filter chips.
    kinds_off: HashSet<EventKind>,
    /// Days shown in a project timeline (0: 7).
    span: i64,
    note: project::NoteState,
    handover: Option<handover::Draft>,
}

pub fn show_tab(app: &mut App, ui: &mut egui::Ui, project: Option<ProjectId>, tab: TabId) {
    let rect = ui.max_rect();
    ui.painter().rect_filled(rect, CornerRadius::ZERO, c::doc());
    match project {
        None => home::show(app, ui, tab),
        Some(p) => project::show(app, ui, p, tab),
    }
}

/// Switch this tab between all projects and one project.
fn retarget(app: &mut App, tab: TabId, project: Option<ProjectId>) {
    for set in app.ui.tabsets.values_mut() {
        if let Some(t) = set.tabs.iter_mut().find(|t| t.id == tab) {
            t.kind = TabKind::Timeline { project };
        }
    }
}

pub fn kind_icon(k: EventKind) -> &'static str {
    match k {
        EventKind::Session => icons::TERMINAL,
        EventKind::Messages => icons::MESSAGES_SQUARE,
        EventKind::Pin => icons::PIN,
        EventKind::Commit => icons::GIT_COMMIT_HORIZONTAL,
        EventKind::File => icons::FILE_TEXT,
        EventKind::Collab => icons::USERS,
    }
}

/// One timeline row: time, kind icon, title (and the kind in words when `kind_label`).
fn event_row(app: &mut App, ui: &mut egui::Ui, ev: &Event, project: ProjectId, kind_label: bool) {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 30.0), Sense::click());
    let name = format!("{} {} {}", fmt::hm(ev.at), ev.kind.label(), ev.title);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Link, true, &name));
    if resp.hovered() {
        ui.painter().rect_filled(rect, CornerRadius::same(6), c::row());
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let cy = rect.center().y;
    let p = ui.painter();
    p.text(Pos2::new(rect.left() + 6.0, cy), Align2::LEFT_CENTER, fmt::hm(ev.at), mono(11.0), c::text_3());
    p.text(Pos2::new(rect.left() + 56.0, cy), Align2::CENTER_CENTER, kind_icon(ev.kind), icon_font(13.0), c::text_2());
    let mut right = rect.right() - 6.0;
    if kind_label {
        let lw = crate::shell::widgets::text_width(ui, ev.kind.label(), font(11.5));
        ui.painter().text(Pos2::new(right, cy), Align2::RIGHT_CENTER, ev.kind.label(), font(11.5), c::text_3());
        right -= lw + 10.0;
    }
    let text_rect = Rect::from_min_max(Pos2::new(rect.left() + 70.0, rect.top()), Pos2::new(right, rect.bottom()));
    let cut = crate::shell::widgets::paint_clipped(ui, text_rect, &ev.title, font(13.0), c::text_strong(), true);
    crate::theme::focus_ring(ui, &resp, CornerRadius::same(6));
    let resp = if cut { resp.on_hover_text(&ev.title) } else { resp };
    let resp = match &ev.link {
        Some(EventLink::Commit { sha }) => resp.on_hover_text(format!("커밋 {sha} · 눌러서 해시 복사")),
        _ => resp,
    };
    if resp.clicked() {
        follow(app, ui.ctx(), ev, project);
    }
}

/// Go where a row leads (records, pins, documents, results).
fn follow(app: &mut App, ctx: &egui::Context, ev: &Event, project: ProjectId) {
    let host = HostKey::Local;
    match &ev.link {
        Some(EventLink::Session { id }) => super::history::open_session_records(app, host, *id),
        Some(EventLink::Message { id }) => super::history::open_message(app, host, *id, Vec::new()),
        Some(EventLink::Pin { id }) => super::history::open_pin(app, host, *id, None),
        Some(EventLink::Commit { sha }) => {
            ctx.copy_text(sha.clone());
            app.toast(crate::state::ToastKind::Success, "커밋 해시를 복사했어요");
        }
        Some(EventLink::File { workspace_id: Some(w), path }) => {
            let ws = WsKey { host, id: *w };
            crate::shell::actions::select_workspace(app, project, ws);
            app.ui.open_tab(ws, TabKind::Doc { ws, path: path.clone() });
        }
        Some(EventLink::File { workspace_id: None, path }) => app.toast_info(&format!("파일: {path}")),
        Some(EventLink::Collab { request, .. }) => super::collab::open_result(app, host, *request),
        None => {}
    }
}

/// Filter chips for the record kinds.
fn kind_chips(app: &mut App, ui: &mut egui::Ui) {
    for k in EventKind::ALL {
        let on = !app.feat.timeline.kinds_off.contains(&k);
        if fmt::chip_button(ui, k.label(), on, false)
            .on_hover_text(if on { "눌러서 숨기기" } else { "눌러서 보이기" })
            .clicked()
        {
            if on {
                app.feat.timeline.kinds_off.insert(k);
            } else {
                app.feat.timeline.kinds_off.remove(&k);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_has_an_icon_and_label() {
        let icons: HashSet<&str> = EventKind::ALL.iter().map(|k| kind_icon(*k)).collect();
        assert_eq!(icons.len(), EventKind::ALL.len());
        assert!(EventKind::ALL.iter().all(|k| !k.label().is_empty()));
    }
}
