//! An AI asks to work in a separate folder. The worktree is made only after the person allows it
//! here: above the session bar of the conversation that asks, and in the drawer of its workers.

use super::overview;
use crate::App;
use crate::client::HostKey;
use crate::shell::data;
use crate::state::Page;
use crate::theme::{self, c, font, medium};
use egui::{Margin, RichText};
use runwick_core::api::collab::{AnswerSplit, CollabAnswerSplit, SplitAsk};
use runwick_core::api::sessions::SessionId;

/// Height of the question above the session bar.
pub const HEIGHT: f32 = 62.0;

pub fn of(app: &mut App, host: HostKey, parent: SessionId) -> Option<SplitAsk> {
    overview(app, host).data?.split_asks.iter().find(|a| a.parent_id == parent).cloned()
}

pub fn show(app: &mut App, ui: &mut egui::Ui, host: HostKey, parent: SessionId) {
    let Some(ask) = of(app, host, parent) else { return };
    let mut answer = None;
    egui::Frame::new().fill(c::ember_bg()).inner_margin(Margin::symmetric(12, 8)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let line = egui::vec2(ui.available_width(), HEIGHT - 16.0);
        ui.allocate_ui_with_layout(line, egui::Layout::right_to_left(egui::Align::Center), |ui| {
            for (label, allow) in [("분리 허용", true), ("같은 폴더에서", false)] {
                let resp = if allow { theme::primary_button(ui, label) } else { theme::secondary_button(ui, label) };
                crate::terminal::verify::target(label, resp.rect);
                if resp.clicked() {
                    answer = Some(allow);
                }
            }
            ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.add_space(4.0);
                ui.add(
                    egui::Label::new(
                        RichText::new("AI가 이 일을 별도 폴더에서 하려고 해요 · 디스크를 더 써요")
                            .font(medium(12.5))
                            .color(c::text_strong()),
                    )
                    .truncate(),
                );
                let what = format!("{} · branch {}", ask.title, ask.branch);
                theme::truncated(ui, &what, font(12.0), c::text_2()).on_hover_text(&what);
            });
        });
    });
    if let Some(allow) = answer {
        app.hub.call::<CollabAnswerSplit>(host, AnswerSplit { id: ask.id, allow }, |app, res| {
            if let Err(e) = res {
                app.toast_error(&e.message);
            }
        });
    }
}

/// Say once that a conversation which is not on screen waits for an answer.
pub fn tell(app: &mut App) {
    let host = HostKey::Local;
    let Some(asks) = overview(app, host).data.map(|o| o.split_asks.clone()) else { return };
    for ask in asks {
        let shown = app.ui.page == Page::Work && app.ui.focused_session() == Some((host, ask.parent_id));
        if app.feat.collab.told_asks.insert(ask.id) && !shown {
            let title = data::all_sessions(app, host)
                .data
                .and_then(|l| l.iter().find(|s| s.session.id == ask.parent_id).map(|s| s.session.title.clone()))
                .unwrap_or_else(|| "다른 세션".into());
            app.toast_info(&format!("'{title}'에서 AI가 폴더 분리를 허용해 달라고 해요"));
        }
    }
}
