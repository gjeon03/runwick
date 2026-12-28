//! Drawing of the assistant tab: a head (the conversation's CLI, `이전 대화 ▾`, `새 대화`), the
//! conversation's terminal or dialogue, and under it the strip for the assistant's cards
//! ([`card_area`]).
//! Without a conversation of this computer, the tab offers to start one.

use super::chat::{self, Face};
use super::{CHOICES, inherit_from, pick};
use crate::App;
use crate::client::HostKey;
use crate::icons;
use crate::shell::{data, widgets};
use crate::terminal::verify;
use crate::theme::{self, Seg, c, font, icon, icon_font, medium, semibold, ty};
use egui::{Align2, CornerRadius, Pos2, Rect, RichText, Sense, Stroke, UiBuilder, Vec2};
use runwick_core::api::assistant::{Card, CardStatus};
use runwick_core::api::chat::Mode;
use runwick_core::api::sessions::{SessionId, SessionInfo, Tool};

const HEAD: f32 = 40.0;
const NOTE_LINE: f32 = 28.0;
const CODEX_NOTE: &str = "Codex는 Runwick에 연결할 때 권한 상승 승인이 필요해요. Codex 설정이 자동으로 거절하면 비서 명령이 동작하지 않아요.";
const FIRST_RUN: &str = "처음 한 번 Claude Code가 이 폴더를 믿는지 물을 수 있어요.";
const TAKE_OVER: &str = "지금 대화가 맡긴 일은 새 대화가 이어받아요. 지금 대화는 그대로 남아요.";

pub fn show(app: &mut App, ui: &mut egui::Ui) {
    let area = ui.available_rect_before_wrap();
    let q = super::conversations(app);
    let Some(state) = q.data else {
        let text = match q.error {
            Some(e) => format!("비서 대화를 불러오지 못했어요: {}", e.message),
            None => "비서 대화를 불러오는 중…".into(),
        };
        widgets::empty_note(ui, &text);
        return;
    };
    let list = &state.conversations;
    let chosen = app.ui.assistant_session;
    let st = &mut app.feat.assistant;
    if st
        .fresh
        .as_ref()
        .is_some_and(|f| Some(f.session.id) != chosen || list.iter().any(|c| c.session.id == f.session.id))
    {
        st.fresh = None;
    }
    let shown = pick(list, chosen, st.fresh.as_ref()).cloned();
    // Nothing of this computer yet, or only the conversation shown: the CLI may ask about the folder.
    let first = list
        .iter()
        .all(|c| c.session.origin_device.is_some() || shown.as_ref().is_some_and(|s| s.session.id == c.session.id));
    // A new conversation gets the room under the head (it has no cards yet).
    let room = Rect::from_min_max(Pos2::new(area.left(), area.top() + HEAD), area.max);
    st.grid = Some(crate::terminal::grid_for(ui.ctx(), card_area(room, 0.0).0.size()));
    if shown.is_none() {
        st.focus = false;
        st.picking = false;
    }

    let mut top = area.top();
    if !list.is_empty() || shown.is_some() {
        let rect = Rect::from_min_size(area.min, Vec2::new(area.width(), HEAD));
        head(app, ui, rect, list, shown.as_ref());
        top = rect.bottom();
    }
    let Some(conv) = shown else {
        empty(app, ui, Rect::from_min_max(Pos2::new(area.left(), top), area.max));
        return;
    };
    if app.feat.assistant.picking {
        let rect = Rect::from_min_max(Pos2::new(area.left(), top), area.max);
        // Shown from this computer: it hands its work over and the new one is not the first.
        let inherit = inherit_from(Some(&conv)).is_some();
        let used = ui.scope_builder(UiBuilder::new().max_rect(rect), |ui| picker(app, ui, inherit)).response;
        ui.painter().hline(area.x_range(), used.rect.bottom() - 0.5, Stroke::new(1.0, c::line()));
        top = used.rect.bottom();
    }
    let face = chat::face(app, &conv);
    if first && conv.session.tool == Tool::Claude && matches!(face, Face::Terminal | Face::Saved) {
        let line = Rect::from_min_size(Pos2::new(area.left(), top), Vec2::new(area.width(), NOTE_LINE));
        ui.painter().text(
            Pos2::new(line.left() + 20.0, line.center().y),
            Align2::CENTER_CENTER,
            icons::INFO,
            icon_font(12.0),
            c::text_3(),
        );
        let text = Rect::from_min_max(Pos2::new(line.left() + 32.0, line.top()), line.max - Vec2::new(12.0, 0.0));
        if widgets::paint_clipped(ui, text, FIRST_RUN, font(ty::SMALL), c::text_3(), true) {
            ui.interact(text, ui.scope_id().with("assistant-first-run"), Sense::hover()).on_hover_text(FIRST_RUN);
        }
        top = line.bottom();
    }
    let rest = Rect::from_min_max(Pos2::new(area.left(), top), area.max);
    let cards = super::cards::of(app, &conv);
    match face {
        Face::Waiting => return chat::show_waiting(app, ui, rest, conv.session.id),
        Face::Chat => {
            if std::mem::take(&mut app.feat.assistant.focus) {
                chat::focus(app, conv.session.id);
            }
            return chat::show(app, ui, rest, &conv, &cards, chat::Place::Assistant);
        }
        Face::Terminal | Face::Saved => {}
    }
    super::cards::begin(app, &cards, None);
    // In the dialogue the others stand with their answers.
    let mut below = cards.clone();
    if face == Face::Saved && crate::views::conversation::places_cards(app, ui.ctx(), HostKey::Local, conv.session.id) {
        std::sync::Arc::make_mut(&mut below).retain(|c| c.status == CardStatus::Waiting);
    }
    let strip = super::cards::strip_height(&below, super::cards::expanded(app));
    let (terminal, strip) = card_area(rest, strip);
    show_terminal(app, ui, terminal, conv.session.id, &cards, face);
    if strip.height() > 0.0 {
        super::cards::show(app, ui, strip, &below, None);
    }
}

/// Split the area under the head into the terminal and, below it, the card strip `strip` high
/// (at most half of `rect`). They never overlap; without cards the terminal gets everything.
pub fn card_area(rect: Rect, strip: f32) -> (Rect, Rect) {
    let strip = strip.max(0.0).min(rect.height().max(0.0) / 2.0);
    let split = rect.bottom() - strip;
    (
        Rect::from_min_max(rect.min, Pos2::new(rect.right(), split)),
        Rect::from_min_max(Pos2::new(rect.left(), split), rect.max),
    )
}

fn show_terminal(app: &mut App, ui: &mut egui::Ui, rect: Rect, session: SessionId, cards: &[Card], face: Face) {
    if std::mem::take(&mut app.feat.assistant.focus) {
        // The panel head (or a center terminal) holds focus now; the terminal takes it when drawn.
        ui.ctx().memory_mut(|m| {
            if let Some(id) = m.focused() {
                m.surrender_focus(id);
            }
        });
        crate::terminal::focus(app, HostKey::Local, session);
    }
    let mut child = ui.new_child(UiBuilder::new().max_rect(rect).id_salt(("assistant-term", session)));
    child.set_clip_rect(rect.intersect(ui.clip_rect()));
    if face == Face::Terminal {
        crate::terminal::show_in_rect(app, &mut child, HostKey::Local, session, rect, true);
    } else {
        crate::views::conversation::show_with_cards(app, &mut child, HostKey::Local, session, true, cards);
    }
}

fn head(app: &mut App, ui: &mut egui::Ui, rect: Rect, list: &[SessionInfo], shown: Option<&SessionInfo>) {
    let asking = super::cards::asking(app);
    ui.painter().hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, c::line()));
    let cy = rect.center().y;
    if let Some(s) = shown {
        let badge = Rect::from_center_size(Pos2::new(rect.left() + 22.0, cy), Vec2::splat(20.0));
        theme::paint_tool_badge(ui.painter(), badge, s.session.tool, c::control());
        let name = s.session.tool.label();
        let x = badge.right() + 8.0;
        ui.painter().text(Pos2::new(x, cy), Align2::LEFT_CENTER, name, medium(12.5), c::text_strong());
        if let Some(device) = &s.session.origin_device {
            let at = Pos2::new(x + widgets::text_width(ui, name, medium(12.5)) + 8.0, cy);
            let w = widgets::device_badge(ui, at, device, false);
            let r = Rect::from_min_size(Pos2::new(at.x, cy - 8.5), Vec2::new(w, 17.0));
            ui.interact(r, ui.scope_id().with("assistant-device"), Sense::hover())
                .on_hover_text(format!("{device}에서 동기화한 기록 · 읽기 전용"));
        }
    }
    if let Some(s) = shown {
        mode_switch(app, ui, rect, s);
    }
    let buttons = rect.shrink2(Vec2::new(10.0, 0.0));
    let layout = egui::Layout::right_to_left(egui::Align::Center);
    ui.scope_builder(UiBuilder::new().max_rect(buttons).layout(layout), |ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        if shown.is_some() {
            let new = widgets::pill_button(ui, Some(icons::PLUS), "새 대화", 26.0, c::row());
            verify::target("assistant:new", new.rect);
            if new.on_hover_text("CLI를 골라 새 대화를 시작해요").clicked() {
                app.feat.assistant.picking = !app.feat.assistant.picking;
                super::forget_choice(app);
            }
        }
        let others_ask = asking.iter().any(|id| shown.is_none_or(|s| s.session.id != *id));
        let history = menu_pill(ui, "이전 대화", !list.is_empty(), others_ask);
        verify::target("assistant:history", history.rect);
        let mut picked = None;
        egui::Popup::menu(&history).width(320.0).show(|ui| {
            for conv in list {
                let on = shown.is_some_and(|s| s.session.id == conv.session.id);
                if history_row(ui, conv, on, asking.contains(&conv.session.id)).clicked() {
                    picked = Some(conv.session.id);
                    ui.close();
                }
            }
        });
        if let Some(id) = picked {
            app.ui.assistant_session = Some(id);
            app.feat.assistant.focus = true;
            app.feat.assistant.picking = false;
        }
    });
}

/// `채팅 | 터미널`, next to the name of the CLI: how the conversation shown runs.
fn mode_switch(app: &mut App, ui: &mut egui::Ui, rect: Rect, shown: &SessionInfo) {
    let selected = match chat::face(app, shown) {
        Face::Chat => 0,
        Face::Terminal => 1,
        Face::Waiting | Face::Saved => return,
    };
    let name = widgets::text_width(ui, shown.session.tool.label(), medium(12.5));
    let at = Rect::from_min_max(Pos2::new(rect.left() + 52.0 + name, rect.top()), rect.max);
    let layout = egui::Layout::left_to_right(egui::Align::Center);
    let ready = !chat::changing(app, shown.session.id);
    let mut child = ui.new_child(UiBuilder::new().max_rect(at).id_salt("assistant-mode").layout(layout));
    let items = [Seg::text("채팅"), Seg::text("터미널")];
    let clicked = child.add_enabled_ui(ready, |ui| theme::segmented(ui, &items, selected, 22.0)).inner;
    let used = child.min_rect();
    let (chat, terminal) = used.split_left_right_at_fraction(0.46);
    verify::target("assistant:mode:chat", chat);
    verify::target("assistant:mode:terminal", terminal);
    if let Some(i) = clicked {
        let mode = if i == 0 { Mode::Chat } else { Mode::Terminal };
        let grid = app.feat.assistant.grid.unwrap_or(super::FALLBACK_GRID);
        chat::set_mode(app, shown.session.id, mode, grid);
    }
}

/// `이전 대화 ▾`: a pill with a chevron that opens the list of conversations; with a dot when
/// another conversation waits for an answer.
fn menu_pill(ui: &mut egui::Ui, text: &str, enabled: bool, asks: bool) -> egui::Response {
    let fg = if enabled { c::text() } else { c::text_3() };
    let galley = ui.painter().layout_no_wrap(text.to_string(), font(ty::SMALL), fg);
    let size = Vec2::new(galley.size().x + 36.0, 26.0);
    let (rect, resp) = ui.allocate_exact_size(size, if enabled { Sense::click() } else { Sense::hover() });
    let label = if asks { format!("{text}, 확인할 카드 있음") } else { text.to_string() };
    resp.widget_info(move || egui::WidgetInfo::labeled(egui::Role::Button, enabled, &label));
    let bg = if enabled && (resp.hovered() || resp.has_focus()) { c::control_hover() } else { c::row() };
    ui.painter().rect_filled(rect, CornerRadius::same(6), bg);
    ui.painter().galley(Pos2::new(rect.left() + 10.0, rect.center().y - galley.size().y / 2.0), galley, fg);
    ui.painter().text(
        Pos2::new(rect.right() - 13.0, rect.center().y),
        Align2::CENTER_CENTER,
        icons::CHEVRON_DOWN,
        icon_font(12.0),
        fg,
    );
    if asks {
        ui.painter().circle_filled(Pos2::new(rect.right() - 3.0, rect.top() + 3.0), 3.5, c::ember());
    }
    theme::focus_ring(ui, &resp, CornerRadius::same(6));
    if asks {
        resp.on_hover_text("이전 비서 대화를 골라 봐요 · 허용을 기다리는 대화가 있어요")
    } else if enabled {
        resp.on_hover_text("이전 비서 대화를 골라 봐요")
    } else {
        resp.on_hover_text("아직 대화가 없어요")
    }
}

/// A conversation of `이전 대화`; one with a card that waits for an answer (`asks`) says so.
fn history_row(ui: &mut egui::Ui, conv: &SessionInfo, on: bool, asks: bool) -> egui::Response {
    let s = &conv.session;
    let (r, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 40.0), Sense::click());
    let when = data::ago(data::last_activity(s, conv.live.as_ref()));
    let sub = match &s.origin_device {
        Some(device) => format!("{device}의 기록 · {} · {when}", s.tool.label()),
        None => format!("{} · {when}", s.tool.label()),
    };
    let sub = if asks { format!("확인 대기 · {sub}") } else { sub };
    let label = format!("{} — {sub}", s.title);
    resp.widget_info(move || egui::WidgetInfo::selected(egui::Role::ListItem, true, on, &label));
    if on || resp.hovered() || resp.has_focus() {
        ui.painter().rect_filled(r, CornerRadius::same(theme::size::RADIUS_SM), c::control());
    }
    if on {
        ui.painter().text(
            Pos2::new(r.left() + 14.0, r.center().y),
            Align2::CENTER_CENTER,
            icons::CHECK,
            icon_font(12.0),
            c::text(),
        );
    }
    let x = r.left() + 28.0;
    let end = if asks { r.right() - 24.0 } else { r.right() - 8.0 };
    let title = Rect::from_min_max(Pos2::new(x, r.top() + 4.0), Pos2::new(end, r.top() + 21.0));
    if asks {
        ui.painter().circle_filled(Pos2::new(r.right() - 14.0, title.center().y), 3.5, c::ember());
    }
    widgets::paint_clipped(ui, title, &s.title, medium(12.5), c::text_strong(), true);
    let line = Rect::from_min_max(Pos2::new(x, r.top() + 21.0), Pos2::new(r.right() - 8.0, r.top() + 37.0));
    widgets::paint_clipped(ui, line, &sub, font(11.5), c::text_3(), true);
    resp
}

/// No conversation of this computer to show: what the assistant is and how to start it.
fn empty(app: &mut App, ui: &mut egui::Ui, rect: Rect) {
    let inner = rect.shrink2(Vec2::new(20.0, 0.0));
    let layout = egui::Layout::top_down(egui::Align::Min);
    ui.scope_builder(UiBuilder::new().max_rect(inner).layout(layout), |ui| {
        ui.spacing_mut().item_spacing.y = 6.0;
        ui.add_space(28.0);
        ui.label(icon(icons::BOT, 22.0, c::text_3()));
        ui.add_space(4.0);
        ui.label(RichText::new("비서").font(semibold(ty::PANEL_TITLE)).color(c::text_strong()));
        let about = "말로 부탁하면 프로젝트 등록, 세션 시작, 일 맡기기, 기록 찾기를 대신 해요.";
        ui.add(egui::Label::new(RichText::new(about).font(font(ty::BODY)).color(c::text_2())).wrap());
        ui.add_space(10.0);
        choose_tool(app, ui);
        ui.add_space(4.0);
        start_button(app, ui, "비서 시작");
        tool_note(app, ui);
    });
}

/// `새 대화`: pick the CLI and start; the conversation shown hands its open work over.
fn picker(app: &mut App, ui: &mut egui::Ui, inherit: bool) {
    egui::Frame::new().fill(c::panel_2()).inner_margin(egui::Margin::symmetric(14, 12)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 8.0;
        ui.label(RichText::new("새 대화").font(medium(ty::BODY)).color(c::text_strong()));
        choose_tool(app, ui);
        ui.horizontal(|ui| {
            start_button(app, ui, "새 대화 시작");
            if theme::secondary_button(ui, "취소").clicked() {
                app.feat.assistant.picking = false;
                super::forget_choice(app);
            }
        });
        tool_note(app, ui);
        if inherit {
            ui.add(egui::Label::new(RichText::new(TAKE_OVER).font(font(ty::SMALL)).color(c::text_3())).wrap());
        }
    });
}

fn choose_tool(app: &mut App, ui: &mut egui::Ui) {
    let current = super::tool(app);
    let selected = CHOICES.iter().position(|t| *t == current).unwrap_or(0);
    let items = CHOICES.map(|t| Seg::text(t.label()));
    if let Some(i) = theme::segmented(ui, &items, selected, 26.0)
        && app.feat.assistant.starting.is_none()
    {
        super::choose(app, CHOICES[i]);
    }
}

fn start_button(app: &mut App, ui: &mut egui::Ui, label: &str) {
    let starting = app.feat.assistant.starting.is_some();
    let text = if starting { "시작하는 중…" } else { label };
    let resp = ui.add_enabled_ui(!starting, |ui| theme::primary_button(ui, text)).inner;
    verify::target("assistant:start", resp.rect);
    if resp.clicked() {
        let tool = super::tool(app);
        super::start(app, tool);
    }
}

/// Under the start button: Codex's permission constraint.
fn tool_note(app: &mut App, ui: &mut egui::Ui) {
    if super::tool(app) != Tool::Codex {
        return;
    }
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.label(icon(icons::TRIANGLE_ALERT, 12.0, c::text_2()));
        ui.add(egui::Label::new(RichText::new(CODEX_NOTE).font(font(ty::SMALL)).color(c::text_2())).wrap());
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::assistant::cards::tests::card;
    use crate::views::assistant::tests::{conversation, seed};
    use egui::{Pos2, Vec2};
    use runwick_core::api::assistant::{AssistantCards, CardItem, CardKind, CardTarget};
    use runwick_core::api::projects::ById;
    use runwick_core::api::records::{
        ConversationMessage, ConversationPage, ConversationQuery, RecordsConversationPage, Role,
    };
    use runwick_core::api::sessions::SessionsGet;

    fn text_rect(shape: &egui::Shape, text: &str) -> Option<Rect> {
        match shape {
            egui::Shape::Text(shape) if shape.galley.text() == text => {
                Some(Rect::from_min_size(shape.pos, shape.galley.size()))
            }
            egui::Shape::Vec(shapes) => shapes.iter().find_map(|shape| text_rect(shape, text)),
            _ => None,
        }
    }

    fn find(output: &egui::FullOutput, text: &str) -> Option<Rect> {
        output.shapes.iter().find_map(|shape| text_rect(&shape.shape, text))
    }

    fn frame(ctx: &egui::Context, app: &mut App, events: Vec<egui::Event>) -> egui::FullOutput {
        frame_in(ctx, app, 700.0, events)
    }

    fn frame_in(ctx: &egui::Context, app: &mut App, height: f32, events: Vec<egui::Event>) -> egui::FullOutput {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(560.0, height))),
            events,
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            egui::CentralPanel::default().show(ui, |ui| show(app, ui));
        });
        output.textures_delta.clear();
        output
    }

    #[test]
    fn without_a_conversation_the_tab_offers_to_start_one() {
        let ctx = egui::Context::default();
        let mut app = App::offline(&ctx);
        seed(&mut app, Vec::new());
        crate::views::assistant::open(&mut app, None);
        let output = frame(&ctx, &mut app, Vec::new());
        assert!(find(&output, "비서 시작").is_some(), "the empty tab offers to start the assistant");
        assert!(find(&output, CODEX_NOTE).is_none(), "Claude Code is the default and needs no note");
        assert_eq!(app.feat.assistant.starting, None, "opening the tab starts nothing by itself");
    }

    #[test]
    fn choosing_codex_shows_the_permission_note() {
        let ctx = egui::Context::default();
        let mut app = App::offline(&ctx);
        seed(&mut app, Vec::new());
        let output = frame(&ctx, &mut app, Vec::new());
        let codex = find(&output, "Codex").expect("the CLI choice offers Codex").center();
        let press = |pressed| egui::Event::PointerButton {
            pos: codex,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(&ctx, &mut app, vec![egui::Event::PointerMoved(codex), press(true)]);
        frame(&ctx, &mut app, vec![press(false)]);
        let output = frame(&ctx, &mut app, Vec::new());
        assert_eq!(crate::views::assistant::tool(&mut app), Tool::Codex);
        let start = find(&output, "비서 시작").expect("the start button stays");
        let note = find(&output, CODEX_NOTE).expect("choosing Codex explains its permission constraint");
        assert!(note.top() >= start.bottom(), "the note is under the button");
        assert!(find(&output, FIRST_RUN).is_none(), "the Claude Code line is only for Claude Code");
        assert_eq!(app.feat.assistant.starting, None);
    }

    #[test]
    fn a_conversation_shows_its_cli_and_a_new_one_takes_over_only_from_this_computer() {
        let ctx = egui::Context::default();
        let mut app = App::offline(&ctx);
        let here = conversation(Tool::Claude, 5, None);
        let synced = conversation(Tool::Codex, 1, Some("MacBook Air"));
        seed(&mut app, vec![synced.clone(), here.clone()]);
        // In its terminal a conversation of Claude Code may ask about the folder.
        crate::views::assistant::chat::tests::before_chat(&mut app);
        let output = frame(&ctx, &mut app, Vec::new());
        assert!(find(&output, "Claude Code").is_some(), "the head names the conversation's CLI");
        assert!(find(&output, "이전 대화").is_some() && find(&output, "새 대화").is_some());
        assert!(find(&output, "비서 시작").is_none(), "a conversation is shown, not the empty tab");
        assert!(find(&output, FIRST_RUN).is_some(), "this computer's only conversation is the first");
        app.feat.assistant.picking = true;
        let output = frame(&ctx, &mut app, Vec::new());
        assert!(find(&output, "새 대화 시작").is_some());
        assert!(find(&output, TAKE_OVER).is_some(), "the new conversation takes over the shown one's work");
        app.ui.assistant_session = Some(synced.session.id);
        let output = frame(&ctx, &mut app, Vec::new());
        assert!(find(&output, "MacBook Air").is_some(), "another computer's record is marked with its computer");
        assert!(find(&output, TAKE_OVER).is_none(), "nothing is taken over from another computer's record");
        assert!(find(&output, FIRST_RUN).is_none(), "this computer already has a conversation");
        assert_eq!(app.feat.assistant.starting, None, "showing conversations starts nothing");
    }

    #[test]
    fn the_card_strip_never_covers_the_terminal() {
        let rect = Rect::from_min_size(Pos2::new(10.0, 20.0), Vec2::new(560.0, 600.0));
        for strip in [0.0, 120.0, 300.0, 450.0, f32::NAN, -5.0] {
            let (terminal, cards) = card_area(rect, strip);
            assert!(terminal.bottom() <= cards.top(), "{strip}: they overlap");
            assert_eq!((terminal.min, cards.max), (rect.min, rect.max), "{strip}: together they fill the area");
            assert_eq!(terminal.bottom(), cards.top(), "{strip}: no gap between them");
            assert_eq!((terminal.width(), cards.width()), (rect.width(), rect.width()));
            assert!(cards.height() <= rect.height() / 2.0, "{strip}: the strip takes at most half");
        }
        assert_eq!(card_area(rect, 0.0).0, rect, "without cards the terminal gets everything");
        assert_eq!(card_area(rect, 120.0).1.height(), 120.0);
        assert_eq!(card_area(rect, 450.0).1.height(), 300.0);
    }

    /// Where ember dots are drawn.
    fn ember_dots(output: &egui::FullOutput) -> Vec<Pos2> {
        fn walk(shape: &egui::Shape, out: &mut Vec<Pos2>) {
            match shape {
                egui::Shape::Circle(c) if c.fill == theme::c::ember() => out.push(c.center),
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, out)),
                _ => {}
            }
        }
        let mut out = Vec::new();
        output.shapes.iter().for_each(|s| walk(&s.shape, &mut out));
        out
    }

    #[test]
    fn the_conversation_list_marks_one_that_waits_for_an_answer() {
        let ctx = egui::Context::default();
        let mut app = App::offline(&ctx);
        let newest = conversation(Tool::Claude, 1, None);
        let mut older = conversation(Tool::Codex, 30, None);
        older.session.title = "어제 대화".into();
        crate::views::assistant::cards::tests::running(&mut older);
        seed(&mut app, vec![newest.clone(), older.clone()]);
        let ask = card(CardKind::SessionStop, CardStatus::Waiting, "멈춰요");
        app.hub.seed::<AssistantCards>(HostKey::Local, &ById { id: newest.session.id }, vec![]);
        app.hub.seed::<AssistantCards>(HostKey::Local, &ById { id: older.session.id }, vec![ask]);
        crate::views::assistant::open(&mut app, None);

        let output = frame(&ctx, &mut app, Vec::new());
        let pill = find(&output, "이전 대화").expect("the head");
        assert!(
            ember_dots(&output).iter().any(|d| pill.expand2(Vec2::new(40.0, 16.0)).contains(*d)),
            "the pill says another conversation asks"
        );
        let press = |pressed| egui::Event::PointerButton {
            pos: pill.center(),
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(&ctx, &mut app, vec![egui::Event::PointerMoved(pill.center()), press(true)]);
        frame(&ctx, &mut app, vec![press(false)]);
        // The menu fades in.
        (0..30).for_each(|_| _ = frame(&ctx, &mut app, Vec::new()));
        let output = frame(&ctx, &mut app, Vec::new());
        let row = find(&output, "어제 대화").expect("the list is open");
        assert!(
            ember_dots(&output).iter().any(|d| (row.top() - 4.0..=row.bottom() + 20.0).contains(&d.y)),
            "its row says it waits: {:?} {row:?}",
            ember_dots(&output)
        );
        assert_eq!(app.ui.assistant_session, None, "opening the list switches nothing");
    }

    /// A conversation in the tab with two questions and their answers, 10 to 4 minutes ago, and
    /// `cards` made so many minutes ago. `dated`: the host says when messages were written.
    fn talk(cards: Vec<(f64, Card)>, dated: bool) -> (egui::Context, App, SessionInfo) {
        let ctx = egui::Context::default();
        let mut app = App::offline(&ctx);
        let conv = conversation(Tool::Claude, 11, None);
        seed(&mut app, vec![conv.clone()]);
        crate::views::assistant::chat::tests::before_chat(&mut app);
        app.hub.seed::<SessionsGet>(HostKey::Local, &ById { id: conv.session.id }, conv.clone());
        let ago = |minutes: f64| runwick_core::now() - chrono::Duration::seconds((minutes * 60.0) as i64);
        let said = [
            (Role::User, "세션 찾아줘", 10.0),
            (Role::Assistant, "찾았어요", 9.0),
            (Role::User, "하나 시작해 줘", 5.0),
            (Role::Assistant, "시작했어요", 4.0),
        ];
        let message = |(seq, (role, text, minutes)): (usize, (Role, &str, f64))| ConversationMessage {
            seq: seq as i64,
            id: uuid::Uuid::now_v7(),
            role,
            text: text.into(),
            truncated: false,
            at: dated.then(|| ago(minutes)),
        };
        let messages = said.into_iter().enumerate().map(message).collect();
        app.hub.seed::<RecordsConversationPage>(
            HostKey::Local,
            &ConversationQuery { session_id: conv.session.id, before: None, until: None },
            ConversationPage { messages, has_older: false, next_at: None },
        );
        let mut cards: Vec<Card> =
            cards.into_iter().map(|(minutes, card)| Card { created_at: ago(minutes), ..card }).collect();
        cards.sort_by_key(|c| std::cmp::Reverse(c.created_at));
        app.hub.seed::<AssistantCards>(HostKey::Local, &ById { id: conv.session.id }, cards);
        crate::views::assistant::open(&mut app, None);
        (ctx, app, conv)
    }

    /// Where the tab shows each of `texts`, after a few frames at `height`.
    fn tops<const N: usize>(ctx: &egui::Context, app: &mut App, texts: [&str; N]) -> [f32; N] {
        (0..3).for_each(|_| _ = frame_in(ctx, app, 1100.0, Vec::new()));
        let output = frame_in(ctx, app, 1100.0, Vec::new());
        texts.map(|t| find(&output, t).unwrap_or_else(|| panic!("{t} is shown")).top())
    }

    fn places(count: usize) -> Card {
        let item = |n| CardItem { label: format!("찾은 세션 {n}"), target: CardTarget::default() };
        Card { items: (1..=count).map(item).collect(), ..card(CardKind::Results, CardStatus::Done, "세션 목록") }
    }

    #[test]
    fn cards_stand_below_the_answer_they_belong_to() {
        let cards = vec![
            (9.5, places(2)),
            (4.5, card(CardKind::SessionStart, CardStatus::Done, "세션 시작 카드")),
            (0.1, card(CardKind::SessionStop, CardStatus::Waiting, "멈춰도 될까요")),
        ];
        let (ctx, mut app, conv) = talk(cards.clone(), true);
        app.ui.set_conversation((HostKey::Local, conv.session.id), true);
        let order = [
            "찾았어요",
            "세션 목록",
            "찾은 세션 2",
            "하나 시작해 줘",
            "시작했어요",
            "세션 시작 카드",
            "세션 상태",
            "멈춰도 될까요",
        ];
        let found = tops(&ctx, &mut app, order);
        assert!(found.windows(2).all(|w| w[0] < w[1]), "{order:?}: {found:?}");

        // Without the dialogue, or without its times, the cards stay together below the terminal.
        app.ui.set_conversation((HostKey::Local, conv.session.id), false);
        let found = tops(&ctx, &mut app, ["멈춰도 될까요", "세션 시작 카드", "세션 목록"]);
        assert!(found.windows(2).all(|w| w[0] < w[1]), "{found:?}");
        let (ctx, mut app, conv) = talk(cards, false);
        app.ui.set_conversation((HostKey::Local, conv.session.id), true);
        let found = tops(&ctx, &mut app, ["시작했어요", "세션 상태", "멈춰도 될까요", "세션 시작 카드", "세션 목록"]);
        assert!(found.windows(2).all(|w| w[0] < w[1]), "{found:?}");
    }

    #[test]
    fn a_long_list_of_places_opens_in_its_answer() {
        let (ctx, mut app, conv) = talk(vec![(9.5, places(8))], true);
        app.ui.set_conversation((HostKey::Local, conv.session.id), true);
        let [_, _, more] = tops(&ctx, &mut app, ["세션 목록", "찾은 세션 5", "3개 더 보기"]);
        let output = frame_in(&ctx, &mut app, 1100.0, Vec::new());
        assert!(find(&output, "찾은 세션 6").is_none());
        let at = find(&output, "3개 더 보기").unwrap().center();
        assert!((at.y - more).abs() < 20.0);
        let press = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame_in(&ctx, &mut app, 1100.0, vec![egui::Event::PointerMoved(at), press(true)]);
        frame_in(&ctx, &mut app, 1100.0, vec![press(false)]);
        let [last, less, next] = tops(&ctx, &mut app, ["찾은 세션 8", "접기", "하나 시작해 줘"]);
        assert!(last < less && less < next);
    }
}
