//! The two views of an agent session: the dialogue and the terminal. A session that can run as a
//! chat ([`chat::eligible`]) is written to in the dialogue, and a press on a view changes how it
//! runs. For all others the dialogue shows what is saved above the real terminal, which alone
//! handles input, approval prompts and resume.
pub(crate) mod artifacts;
pub(crate) mod markdown;
mod transcript;

use crate::App;
use crate::client::HostKey;
use crate::state::{TabKind, WsKey};
use crate::theme::{self, c, font};
use crate::views::assistant::chat::{self, Face, Place};
use egui::{Align, Layout, Rect, RichText, Ui, UiBuilder, pos2};
use runwick_core::api::assistant::Card;
use runwick_core::api::chat::Mode;
use runwick_core::api::projects::ById;
use runwick_core::api::sessions::{AttentionKind, Phase, SessionId, SessionInfo, SessionLive, SessionsGet};

/// The bar that says how a session runs when the view does not fit to it.
const BAR: f32 = 44.0;

/// What the pane of a session shows that can run as a chat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PaneFace {
    Chat,
    /// The dialogue, while a terminal runs the session.
    DialogueOverTerminal,
    Terminal,
    /// The terminal was asked for, while the session runs as a chat.
    TerminalOverChat,
}

/// A view never changes how a session runs. `mode` is not known at first.
fn pane_face(dialogue: bool, running: bool, mode: Option<Mode>) -> PaneFace {
    match (dialogue, mode) {
        (true, Some(Mode::Chat)) => PaneFace::Chat,
        (true, Some(Mode::Terminal)) if !running => PaneFace::Chat,
        (true, _) => PaneFace::DialogueOverTerminal,
        (false, Some(Mode::Chat)) if running => PaneFace::TerminalOverChat,
        (false, _) => PaneFace::Terminal,
    }
}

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
    draw(app, ui, host, session, connection_chip, &[], true);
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
    draw(app, ui, host, session, connection_chip, cards, false);
}

fn draw(
    app: &mut App,
    ui: &mut Ui,
    host: HostKey,
    session: SessionId,
    connection_chip: bool,
    cards: &[Card],
    chats: bool,
) {
    let area = ui.max_rect();
    let info = app.hub.query::<SessionsGet>(host, &ById { id: session }).data;
    let Some(info) = info.filter(|s| s.session.tool.is_agent()) else {
        crate::terminal::show_in_rect(app, ui, host, session, area, connection_chip);
        return;
    };

    let key = (host, session);
    let input_id = ui.scope_id().with(("terminal", host, session));
    let mut dialogue = app.ui.shows_conversation(key);
    let face = (chats && chat::eligible(host, &info.session)).then(|| chat::face(app, &info));
    let face = face.filter(|f| *f != Face::Saved);
    let header = Rect::from_min_max(area.min, pos2(area.right(), (area.top() + 33.0).min(area.bottom())));
    ui.painter().rect_filled(header, 0.0, c::nav());
    let mut head = region(ui, header.shrink2(egui::vec2(7.0, 3.0)), "session-view-mode");
    let mut clicked_view = false;
    let mut pressed = None;
    head.horizontal_centered(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        for (mode, label, name) in [(true, "대화", "대화 보기"), (false, "터미널", "터미널 보기")] {
            let response = ui.selectable_label(dialogue == mode, label);
            crate::terminal::verify::target(name, response.rect);
            let response = response.on_hover_text(name);
            if response.clicked() {
                clicked_view = response.clicked_by(egui::PointerButton::Primary);
                dialogue = mode;
                pressed = Some(if mode { Mode::Chat } else { Mode::Terminal });
                app.ui.set_conversation(key, mode);
            }
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let can_apply = dialogue != app.ui.conversation_default || !app.ui.alternate_session_views.is_empty();
            let label = "모든 세션에 적용";
            let response = ui.add_enabled(can_apply, egui::Button::new(RichText::new(label).small()).frame(false));
            crate::terminal::verify::target(label, response.rect);
            if response.on_hover_text("열려 있는 세션과 앞으로 열 Claude·Codex 세션의 기본 보기로 설정").clicked()
            {
                app.ui.set_all_conversations(dialogue);
                app.toast_info(if dialogue {
                    "모든 에이전트 세션에 대화 보기를 적용했어요"
                } else {
                    "모든 에이전트 세션에 터미널 보기를 적용했어요"
                });
            }
        });
    });
    if clicked_view {
        select_pane(app, ui, key);
        if chat::in_pane(app, host, session) {
            chat::focus(app, session);
        } else {
            ui.memory_mut(|mem| mem.request_focus(input_id));
        }
    }
    let body = Rect::from_min_max(pos2(area.left(), header.bottom()), area.max);
    let live = crate::terminal::live(app, host, session).or_else(|| info.live.clone());
    let running = live.as_ref().is_some_and(|l| matches!(l.phase, Phase::Starting | Phase::Running));
    let needs_answer = live.as_ref().is_some_and(asks);
    if let Some(face) = face {
        let grid = crate::terminal::grid_for(ui.ctx(), body.size());
        // A question that waits is not cut off; the bar leads to it.
        if let Some(mode) = pressed.filter(|_| !needs_answer) {
            chat::set_mode(app, session, mode, grid);
            chat::focus(app, session);
        }
        let mode = match face {
            Face::Chat => Some(Mode::Chat),
            Face::Terminal => Some(Mode::Terminal),
            Face::Waiting | Face::Saved => None,
        };
        match pane_face(dialogue, running, mode) {
            PaneFace::Chat => return chat::show(app, ui, body, &info, &[], Place::Session),
            PaneFace::DialogueOverTerminal => {
                let bar = Rect::from_min_max(pos2(body.left(), (body.bottom() - BAR).max(body.top())), body.max);
                let above = Rect::from_min_max(body.min, pos2(body.right(), bar.top()));
                saved(app, ui, above, host, &info, input_id, cards);
                return run_bar(app, ui, bar, &info, live.as_ref(), mode, grid);
            }
            PaneFace::TerminalOverChat => {
                ui.painter().rect_filled(body, 0.0, c::doc());
                let bar = Rect::from_center_size(body.center(), egui::vec2(body.width(), BAR));
                return run_bar(app, ui, bar, &info, live.as_ref(), mode, grid);
            }
            PaneFace::Terminal => {}
        }
    }
    with_terminal(app, ui, body, host, &info, live.as_ref(), dialogue, connection_chip, cards);
}

/// What the worker drawer shows of a session: the dialogue or the screen, and only with `writes`
/// a terminal that takes keys (under the dialogue, like in a pane). Returns the id of that terminal.
pub fn show_worker(
    app: &mut App,
    ui: &mut Ui,
    host: HostKey,
    info: &SessionInfo,
    dialogue: bool,
    writes: bool,
) -> Option<egui::Id> {
    let area = ui.max_rect();
    let id = ui.scope_id().with(("terminal", host, info.session.id));
    if writes {
        let live = crate::terminal::live(app, host, info.session.id).or_else(|| info.live.clone());
        with_terminal(app, ui, area, host, info, live.as_ref(), dialogue, true, &[]);
        return Some(id);
    }
    if dialogue {
        saved(app, ui, area, host, info, id, &[]);
    } else {
        ui.painter().rect_filled(area, 0.0, c::terminal());
        crate::terminal::show_readonly(app, ui, host, info.session.id);
    }
    None
}

/// The terminal, with what is saved of the dialogue above it if that is asked for.
#[allow(clippy::too_many_arguments)]
fn with_terminal(
    app: &mut App,
    ui: &mut Ui,
    body: Rect,
    host: HostKey,
    info: &SessionInfo,
    live: Option<&SessionLive>,
    dialogue: bool,
    connection_chip: bool,
    cards: &[Card],
) {
    let session = info.session.id;
    let input_id = ui.scope_id().with(("terminal", host, session));
    let running = live.is_some_and(|l| matches!(l.phase, Phase::Starting | Phase::Running));
    let needs_answer = live.is_some_and(asks);
    let mut input = body;
    if dialogue && body.height() > 2.0 {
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
        saved(app, ui, history, host, info, input_id, cards);
        let caption = Rect::from_min_max(pos2(body.left(), divider), pos2(body.right(), input.top()));
        ui.painter().rect_filled(caption, 0.0, c::nav());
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
            if needs_answer { c::yellow() } else { c::text_2() },
        );
    }
    if input.is_positive() {
        crate::terminal::show_in_rect(app, ui, host, session, input, connection_chip);
    }
}

fn asks(live: &SessionLive) -> bool {
    live.attention.as_ref().is_some_and(|a| a.kind != AttentionKind::Notify)
}

/// What is saved of the dialogue.
fn saved(app: &mut App, ui: &mut Ui, rect: Rect, host: HostKey, info: &SessionInfo, input: egui::Id, cards: &[Card]) {
    ui.painter().rect_filled(rect, 0.0, c::doc());
    if rect.height() <= 1.0 {
        return;
    }
    let mut page = region(ui, rect, "session-conversation");
    let ws = WsKey { host, id: info.session.workspace_id };
    let had_modal = app.ui.modal.is_some();
    transcript::show(app, &mut page, ws, info, input, cards);
    if !had_modal && matches!(app.ui.modal, Some(crate::state::Modal::FilePreview { .. })) {
        app.feat.docs.preview_return_focus = Some(input);
    }
}

/// How the session runs (`mode`, once that is known), and the button to run it as the view shows
/// it. Where that would cut off an answer or a question, it says so instead.
fn run_bar(
    app: &mut App,
    ui: &mut Ui,
    rect: Rect,
    info: &SessionInfo,
    live: Option<&SessionLive>,
    mode: Option<Mode>,
    grid: (u16, u16),
) {
    let id = info.session.id;
    let waits = live.is_some_and(asks);
    let busy = live.is_some_and(|l| l.busy);
    let (text, button) = match mode {
        None => ("실행 방식을 확인하는 중…", None),
        Some(Mode::Terminal) if waits => ("터미널에서 확인을 기다리고 있어요", Some("터미널 보기")),
        Some(Mode::Chat) if waits => ("채팅에서 확인을 기다리고 있어요", Some("대화 보기")),
        Some(Mode::Terminal) => ("터미널로 실행 중이에요", Some("채팅으로 바꾸기")),
        Some(Mode::Chat) => ("채팅으로 실행 중이에요", Some("터미널로 바꾸기")),
    };
    let blocked = busy && !waits;
    let text = if blocked { format!("{text} · 답이 끝나면 바꿀 수 있어요") } else { text.to_string() };
    ui.painter().rect_filled(rect, 0.0, c::nav());
    let mut bar = region(ui, rect.shrink2(egui::vec2(12.0, 0.0)), "session-run-bar");
    bar.with_layout(Layout::right_to_left(Align::Center), |ui| {
        if let (Some(label), Some(mode)) = (button, mode) {
            let enabled = !blocked && !chat::changing(app, id);
            let response = ui.add_enabled(enabled, egui::Button::new(RichText::new(label).font(font(12.5))));
            crate::terminal::verify::target("session:run:change", response.rect);
            if response.clicked() {
                if waits {
                    app.ui.set_conversation((HostKey::Local, id), mode == Mode::Chat);
                } else {
                    let other = if mode == Mode::Chat { Mode::Terminal } else { Mode::Chat };
                    chat::set_mode(app, id, other, grid);
                }
                select_pane(app, ui, (HostKey::Local, id));
                crate::terminal::focus(app, HostKey::Local, id);
            }
        }
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            let color = if waits { c::yellow() } else { c::text_2() };
            ui.add(egui::Label::new(RichText::new(text).font(font(12.5)).color(color)).truncate());
        });
    });
}

/// Go to the pane of a session in which something was pressed. A field elsewhere would give the
/// keyboard up only when it is drawn, which may be later in this frame.
fn select_pane(app: &mut App, ui: &Ui, (host, session): (HostKey, SessionId)) {
    ui.memory_mut(|m| m.focused().into_iter().for_each(|id| m.surrender_focus(id)));
    let Some(ws) = app.ui.shown() else { return };
    let set = app.ui.tabset_mut(&ws);
    let shown = set
        .panes()
        .into_iter()
        .find(|(_, tab)| set.tabs.iter().any(|t| t.id == *tab && t.kind == TabKind::Terminal { host, session }));
    if let Some((_, tab)) = shown {
        set.select_tab(tab);
    }
}

#[cfg(test)]
pub(crate) mod tests;
