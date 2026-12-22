//! Agent sessions have two presentations of the same run. Only the real interactive terminal
//! handles keyboard input, IME, approval prompts, input ownership and resume.
pub(crate) mod artifacts;
pub(crate) mod markdown;
mod transcript;

use crate::App;
use crate::client::HostKey;
use crate::state::WsKey;
use crate::theme::{self, c};
use egui::{Align, Layout, Rect, RichText, Ui, UiBuilder, pos2};
use runwick_core::api::assistant::Card;
use runwick_core::api::projects::ById;
use runwick_core::api::sessions::{Phase, SessionId, SessionsGet};

/// Returns a clipped child with a stable id, even when another split shows the same UUID.
fn region(ui: &mut Ui, rect: Rect, name: &'static str) -> Ui {
    let mut child = ui.new_child(UiBuilder::new().max_rect(rect).id_salt(name).layout(Layout::top_down(Align::Min)));
    child.set_clip_rect(rect.intersect(ui.clip_rect()));
    child
}

/// Whether the view draws the cards given to [`show_with_cards`]: it shows the dialogue, and the
/// host says when its messages were written (known once a page was drawn).
pub fn places_cards(app: &App, ctx: &egui::Context, host: HostKey, session: SessionId) -> bool {
    app.ui.shows_conversation((host, session)) && transcript::places_cards(ctx, host, session)
}

pub fn show(app: &mut App, ui: &mut Ui, host: HostKey, session: SessionId, connection_chip: bool) {
    show_with_cards(app, ui, host, session, connection_chip, &[]);
}

/// [`show`] for a conversation with the assistant, whose `cards` stand with the answers.
pub fn show_with_cards(
    app: &mut App,
    ui: &mut Ui,
    host: HostKey,
    session: SessionId,
    connection_chip: bool,
    cards: &[Card],
) {
    let area = ui.max_rect();
    let info = app.hub.query::<SessionsGet>(host, &ById { id: session }).data;
    let Some(info) = info.filter(|s| s.session.tool.is_agent()) else {
        crate::terminal::show_in_rect(app, ui, host, session, area, connection_chip);
        return;
    };

    let key = (host, session);
    let input_id = ui.scope_id().with(("terminal", host, session));
    let mut chat = app.ui.shows_conversation(key);
    let header = Rect::from_min_max(area.min, pos2(area.right(), (area.top() + 33.0).min(area.bottom())));
    ui.painter().rect_filled(header, 0.0, c::NAV);
    let mut head = region(ui, header.shrink2(egui::vec2(7.0, 3.0)), "session-view-mode");
    let mut clicked_view = false;
    head.horizontal_centered(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        for (mode, label, name) in [(true, "대화", "대화 보기"), (false, "터미널", "터미널 보기")] {
            let response = ui.selectable_label(chat == mode, label);
            crate::terminal::verify::target(name, response.rect);
            let response = response.on_hover_text(name);
            if response.clicked() {
                clicked_view = response.clicked_by(egui::PointerButton::Primary);
                chat = mode;
                app.ui.set_conversation(key, mode);
            }
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let can_apply = chat != app.ui.conversation_default || !app.ui.alternate_session_views.is_empty();
            let label = "모든 세션에 적용";
            let response = ui.add_enabled(can_apply, egui::Button::new(RichText::new(label).small()).frame(false));
            crate::terminal::verify::target(label, response.rect);
            if response.on_hover_text("열려 있는 세션과 앞으로 열 Claude·Codex 세션의 기본 보기로 설정").clicked()
            {
                app.ui.set_all_conversations(chat);
                app.toast_info(if chat {
                    "모든 에이전트 세션에 대화 보기를 적용했어요"
                } else {
                    "모든 에이전트 세션에 터미널 보기를 적용했어요"
                });
            }
        });
    });
    if clicked_view {
        ui.memory_mut(|mem| mem.request_focus(input_id));
    }
    let body = Rect::from_min_max(pos2(area.left(), header.bottom()), area.max);
    let mut input = body;
    if chat && body.height() > 2.0 {
        let live = crate::terminal::live(app, host, session).or_else(|| info.live.clone());
        let running = live.as_ref().is_some_and(|l| matches!(l.phase, Phase::Starting | Phase::Running));
        let needs_answer = live
            .as_ref()
            .and_then(|l| l.attention.as_ref())
            .is_some_and(|a| a.kind != runwick_core::api::sessions::AttentionKind::Notify);
        let minimum = crate::terminal::minimum_height(ui.ctx());
        // The CLI keeps enough rows for input and its own menus. A recognized question gets more space.
        let desired = if needs_answer {
            (body.height() * 0.55).max(minimum)
        } else if running {
            (body.height() * 0.28).max(minimum)
        } else {
            75.0
        };
        let input_h = desired.min((body.height() * 0.72).max(1.0));
        input.min.y = body.bottom() - input_h;
        let divider = (input.top() - 22.0).max(body.top());
        let history = Rect::from_min_max(body.min, pos2(body.right(), divider));
        ui.painter().rect_filled(history, 0.0, c::DOC);
        if history.height() > 1.0 {
            let mut page = region(ui, history, "session-conversation");
            let ws = WsKey { host, id: info.session.workspace_id };
            let had_modal = app.ui.modal.is_some();
            transcript::show(app, &mut page, ws, &info, input_id, cards);
            if !had_modal && matches!(app.ui.modal, Some(crate::state::Modal::FilePreview { .. })) {
                app.feat.docs.preview_return_focus = Some(input_id);
            }
        }
        let caption = Rect::from_min_max(pos2(body.left(), divider), pos2(body.right(), input.top()));
        ui.painter().rect_filled(caption, 0.0, c::NAV);
        let caption_text = if needs_answer {
            "CLI 확인 요청"
        } else if running {
            "CLI 입력"
        } else {
            "세션 상태"
        };
        ui.painter().with_clip_rect(caption.intersect(ui.clip_rect())).text(
            pos2(caption.left() + 9.0, caption.center().y),
            egui::Align2::LEFT_CENTER,
            caption_text,
            theme::medium(11.5),
            if needs_answer { c::YELLOW } else { c::TEXT_2 },
        );
    }
    if input.is_positive() {
        crate::terminal::show_in_rect(app, ui, host, session, input, connection_chip);
    }
}

#[cfg(test)]
mod tests;
