//! The box to write in. Enter sends, Shift+Enter starts a new line; while the AI answers, the
//! button stops it and what is written stays.

use super::{Chat, Place, images};
use crate::App;
use crate::icons;
use crate::terminal::verify;
use crate::theme::{self, c, font, icon_font, ty};
use egui::text::{CCursor, CCursorRange};
use egui::text_edit::TextEditState;
use egui::{
    Align2, CornerRadius, Event, ImeEvent, Key, KeyboardShortcut, Margin, Modifiers, Rect, RichText, Sense, Stroke,
    StrokeKind, UiBuilder, Vec2, pos2, vec2,
};
use runwick_core::api::chat::Turn;
use runwick_core::api::sessions::Tool;

const SIDE: f32 = 12.0;
const TOP: f32 = 6.0;
const PAD: Vec2 = vec2(14.0, 11.0);
const BUTTON: f32 = 28.0;
/// Between the text and the line with the button.
const GAP: f32 = 6.0;
/// The box grows with the text up to this many lines, then the text scrolls.
const LINES: f32 = 9.0;

pub enum Press {
    Send,
    Stop,
}

fn text_font() -> egui::FontId {
    font(14.0)
}

fn text_height(ui: &egui::Ui, width: f32, text: &str) -> f32 {
    let room = width - 2.0 * (SIDE + PAD.x);
    let galley = ui.painter().layout(text.to_string(), text_font(), c::text(), room.max(1.0));
    let line = ui.fonts_mut(|f| f.row_height(&text_font()));
    galley.size().y.clamp(line, line * LINES)
}

pub fn height(ui: &egui::Ui, width: f32, text: &str, images: bool) -> f32 {
    let images = if images { images::ROW } else { 0.0 };
    images + TOP + 2.0 * PAD.y + text_height(ui, width, text) + GAP + BUTTON + SIDE
}

/// The Enter that ends a Korean syllable. macOS gives it to the input method, and the window only
/// hears that the key was let go; for the person it is the Enter that sends. `committed` is kept
/// between the frames: the input method has just put in its text, and no key came since.
fn give_back_enter(events: &mut [Event], committed: &mut bool) {
    for event in events {
        match event {
            Event::Ime(ImeEvent::Commit(text)) => *committed = !text.is_empty(),
            Event::Ime(ImeEvent::Preedit { text, .. }) if text.is_empty() => {}
            Event::Key { key: Key::Enter, pressed, .. } if !*pressed => {
                *pressed = std::mem::take(committed);
            }
            Event::Ime(_) | Event::Text(_) | Event::Key { pressed: true, .. } => *committed = false,
            _ => {}
        }
    }
}

/// What is typed goes into the box also after the person pressed a button of the chat or marked a
/// text in it; not after a press elsewhere, or Escape.
fn keep_keyboard(app: &mut App, ui: &egui::Ui, id: egui::Id, area: Rect, chat: &mut Chat) {
    let over = app.ui.covered();
    // It may have taken a while until the box could be drawn. The person who went on in another
    // pane or field meanwhile keeps the keyboard there.
    if chat.wants_focus && !over && chat.place == Place::Session {
        let here = app.ui.focused_session().is_some_and(|(_, s)| chat.view.as_ref().is_some_and(|v| v.session_id == s));
        let frame = ui.ctx().cumulative_frame_nr();
        // The box of another pane only has not heard yet that the person left it.
        let pane = app
            .feat
            .assistant
            .chat
            .chats
            .values()
            .any(|c| c.focused && c.place == Place::Session && c.on_screen(frame));
        let field = ui.memory(|m| m.focused()).filter(|f| *f != id && !pane);
        let elsewhere = field.is_some_and(|f| TextEditState::load(ui.ctx(), f).is_some());
        chat.wants_focus = here && !elsewhere;
    }
    if chat.wants_focus && !over {
        (chat.typing, chat.wants_focus) = (true, false);
        ui.memory_mut(|m| m.request_focus(id));
        return;
    }
    let (pressed, down, escape) = ui.input(|i| {
        let at = i.pointer.any_pressed().then(|| i.pointer.interact_pos()).flatten();
        (at, i.pointer.any_down(), i.key_pressed(Key::Escape))
    });
    if let Some(at) = pressed {
        chat.typing = area.contains(at);
    }
    chat.typing &= !escape;
    if chat.typing && !down && !over && ui.memory(|m| m.focused().is_none()) {
        ui.memory_mut(|m| m.request_focus(id));
    }
}

/// Draw the box in `rect` and say what was pressed. `area` is the whole chat; `asks`: something
/// above the box waits for the person.
pub fn show(
    app: &mut App,
    ui: &mut egui::Ui,
    area: Rect,
    rect: Rect,
    chat: &mut Chat,
    tool: Tool,
    asks: bool,
) -> Option<Press> {
    let id = ui.scope_id().with("write");
    let frame = Rect::from_min_max(pos2(rect.left() + SIDE, rect.top() + TOP), rect.max - Vec2::splat(SIDE));
    keep_keyboard(app, ui, id, area, chat);
    let focused = ui.memory(|m| m.has_focus(id));
    chat.focused = focused;
    let line = if focused { c::text_off() } else { c::line_strong() };
    ui.painter().rect(frame, CornerRadius::same(12), c::panel_2(), Stroke::new(1.0, line), StrokeKind::Inside);

    let mut enter = false;
    if focused {
        let mut committed = ui.data(|d| d.get_temp::<bool>(id)).unwrap_or_default();
        ui.input_mut(|i| give_back_enter(&mut i.events, &mut committed));
        ui.data_mut(|d| d.insert_temp(id, committed));
        enter = !app.shell.keys.composing && crate::shell::keys::take(ui.ctx(), Modifiers::NONE, Key::Enter);
    }
    let hint = match chat.place {
        Place::Assistant => "비서에게 부탁하기".to_string(),
        Place::Session => format!("{}에게 메시지 보내기", tool.label()),
    };
    let inner = frame.shrink2(PAD);
    let mut top = inner.min;
    if !chat.images.is_empty() {
        images::show(ui, Rect::from_min_size(top, vec2(inner.width(), images::ROW)), &mut chat.images);
        top.y += images::ROW;
    }
    let text = Rect::from_min_max(top, pos2(inner.right(), inner.bottom() - BUTTON - GAP + 2.0));
    if std::mem::take(&mut chat.at_end) {
        let mut state = TextEditState::load(ui.ctx(), id).unwrap_or_default();
        let end = CCursor::new(chat.draft.chars().count());
        state.cursor.set_char_range(Some(CCursorRange::one(end)));
        state.store(ui.ctx(), id);
    }
    ui.scope_builder(UiBuilder::new().max_rect(text).id_salt("text"), |ui| {
        egui::ScrollArea::vertical().max_height(text.height()).auto_shrink([false, false]).show(ui, |ui| {
            egui::TextEdit::multiline(&mut chat.draft)
                .id(id)
                .font(text_font())
                .text_color(c::text_strong())
                .frame(egui::Frame::NONE)
                .margin(Margin::ZERO)
                .desired_rows(1)
                .desired_width(f32::INFINITY)
                .return_key(KeyboardShortcut::new(Modifiers::SHIFT, Key::Enter))
                .hint_text(RichText::new(hint).font(text_font()).color(c::text_off()))
                .show(ui);
        });
    });

    let foot = Rect::from_min_max(pos2(inner.left(), inner.bottom() - BUTTON), inner.max);
    let turn = chat.turn();
    let note = match turn {
        _ if asks => "위 질문에 답하면 이어서 해요",
        Turn::Stopping => "멈추는 중…",
        _ if chat.preparing > 0 => "이미지를 읽는 중…",
        Turn::Working if chat.has_message() => "답이 끝나면 보낼 수 있어요",
        _ if focused && !chat.draft.is_empty() => "Shift+Enter로 줄 바꾸기",
        _ => "",
    };
    ui.painter().text(foot.left_center(), Align2::LEFT_CENTER, note, font(ty::SMALL), c::text_3());
    let at = Rect::from_min_size(pos2(foot.right() - BUTTON, foot.top()), Vec2::splat(BUTTON));
    if turn == Turn::Idle {
        let can = chat.can_send();
        let clicked = round_button(ui, at, "assistant:chat:send", icons::ARROW_UP, "보내기", can, true);
        return (clicked || enter && can).then_some(Press::Send);
    }
    let name = if turn == Turn::Stopping {
        "멈추는 중이에요. 그대로면 잠시 뒤 다시 눌러 주세요"
    } else {
        "멈추기"
    };
    round_button(ui, at, "assistant:chat:stop", icons::SQUARE, name, true, false).then_some(Press::Stop)
}

pub(super) fn round_button(
    ui: &mut egui::Ui,
    at: Rect,
    target: &str,
    glyph: &str,
    name: &str,
    enabled: bool,
    primary: bool,
) -> bool {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let response = ui.interact(at, ui.scope_id().with(target), sense);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, name));
    let hot = enabled && (response.hovered() || response.has_focus());
    let (fill, ink) = match (primary, enabled) {
        (_, false) => (c::control(), c::text_off()),
        (true, true) => (if hot { c::ember().gamma_multiply(0.85) } else { c::ember() }, c::on_ember()),
        (false, true) => (if hot { c::control_hover() } else { c::control() }, c::text_strong()),
    };
    ui.painter().circle_filled(at.center(), at.width() / 2.0, fill);
    if glyph == icons::SQUARE {
        let square = Rect::from_center_size(at.center(), Vec2::splat(9.0));
        ui.painter().rect_filled(square, CornerRadius::same(2), ink);
    } else {
        ui.painter().text(at.center(), Align2::CENTER_CENTER, glyph, icon_font(15.0), ink);
    }
    theme::focus_ring(ui, &response, CornerRadius::same(14));
    verify::target(target, at);
    response.on_hover_text(name).clicked() && enabled
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enter(pressed: bool) -> Event {
        Event::Key { key: Key::Enter, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE }
    }

    fn pressed(frames: Vec<Vec<Event>>) -> usize {
        let mut committed = false;
        let mut count = 0;
        for mut events in frames {
            give_back_enter(&mut events, &mut committed);
            count += events.iter().filter(|e| **e == enter(true)).count();
        }
        count
    }

    #[test]
    fn the_enter_that_ends_a_syllable_is_an_enter() {
        let commit = || Event::Ime(ImeEvent::Commit("요".into()));
        let preedit = |text: &str| Event::Ime(ImeEvent::Preedit { text: text.into(), active_range_chars: None });
        assert_eq!(pressed(vec![vec![preedit("요")], vec![preedit(""), commit()], vec![enter(false)]]), 1);
        assert_eq!(pressed(vec![vec![preedit(""), commit(), enter(false)]]), 1, "all in one frame");
        assert_eq!(pressed(vec![vec![commit(), enter(true)], vec![enter(false)]]), 1, "a key that came is not doubled");
        assert_eq!(pressed(vec![vec![enter(false)]]), 0, "let go of an Enter from elsewhere");
        assert_eq!(pressed(vec![vec![commit(), preedit("ㄱ")], vec![enter(false)]]), 0, "the next letter has begun");
        assert_eq!(pressed(vec![vec![commit(), Event::Text(" ".into())], vec![enter(false)]]), 0);
    }
}
