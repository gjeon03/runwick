//! The conversation as rows: what is saved from before, then the host's items. What the person
//! said stands in a box at the right, an answer as text, and what the AI did in between in one
//! line that opens. A row out of sight is not laid out again while nothing in it changed.

use super::{Chat, Place, chip, composer, past::Past};
use crate::App;
use crate::client::HostKey;
use crate::icons;
use crate::shell::widgets;
use crate::state::{TabKind, WsKey};
use crate::terminal::verify;
use crate::theme::{self, c, font, icon, icon_font, medium, mono, semibold, ty};
use crate::views::assistant::cards::inline;
use crate::views::conversation::{artifacts, markdown};
use egui::{
    Align, Align2, CornerRadius, Frame, Label, Margin, Rect, RichText, Sense, Stroke, UiBuilder, Vec2, pos2, vec2,
};
use runwick_core::api::assistant::Card;
use runwick_core::api::chat::{Ask, AskEnd, Body, ChatView, StepState, Turn};
use runwick_core::api::records::{Anchor, MessageId, Role};
use runwick_core::api::sessions::{SessionInfo, Tool};
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use uuid::Uuid;

const SIDE: f32 = 18.0;
/// Text wider than this is hard to read.
const WIDEST: f32 = 780.0;
/// Closer to the top than this, the older messages are read.
const NEAR_TOP: f32 = 300.0;
/// Rows this far out of sight are still drawn.
const MARGIN: f32 = 200.0;
/// The command or the output of a step takes at most this much.
const DETAIL: f32 = 220.0;
/// Claude Code saves this as if the person had said it.
const STOPPED: &str = "[Request interrupted by user";
/// What a person can start with.
const IDEAS: [&str; 3] = ["하던 작업을 찾아줘", "새 프로젝트를 등록해 줘", "Codex에게 리뷰를 맡겨 줘"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Key {
    Past(MessageId),
    Item(u64),
}

#[derive(Default)]
pub struct Memory {
    epoch: Uuid,
    /// How high a row was, and what it showed then.
    heights: HashMap<Key, (u64, f32)>,
    /// Steps, and messages of Runwick, that are open.
    open: HashSet<Key>,
    /// The first row and the height of everything in the last frame.
    first: Option<(Key, f32)>,
    /// Scroll here in the next pass.
    scroll: Option<f32>,
}

/// Something the AI did, and what the person said when it asked first.
struct Step<'a> {
    title: &'a str,
    detail: &'a str,
    output: &'a str,
    state: StepState,
    asked: Option<AskEnd>,
}

enum Row<'a> {
    /// With the number of its pictures.
    Mine(&'a str, u32),
    Relayed(&'a str),
    /// `last`: the turn ends with it, so it offers to copy it.
    Answer {
        text: &'a str,
        last: bool,
    },
    Steps(Vec<Step<'a>>),
    Asked(&'a Ask),
    Note {
        text: &'a str,
        error: bool,
    },
}

struct Placed<'a> {
    key: Key,
    row: Row<'a>,
    /// The saved text is longer than what was read of it.
    cut: Option<MessageId>,
    /// Cards below it.
    cards: Vec<&'a Card>,
}

/// The rows of a conversation and the cards that stand before the first one.
fn rows<'a>(past: &'a Past, view: &'a ChatView, cards: &'a [Card]) -> (Vec<&'a Card>, Vec<Placed<'a>>) {
    let messages: Vec<_> = past.messages().collect();
    let mut said: Vec<_> = messages.iter().map(|m| (m.role == Role::User, m.at)).collect();
    said.extend(view.items.iter().map(|i| (matches!(i.body, Body::Sent { .. }), Some(i.at))));
    let mut slots = inline::place(&said, past.has_older(), None, cards).into_iter();
    let before = slots.next().unwrap_or_default();
    let mut slots: Vec<_> = slots.collect();
    let mut out: Vec<Placed> = Vec::with_capacity(said.len());
    for (m, cards) in messages.iter().zip(&mut slots) {
        let row = match m.role {
            Role::User if m.text.trim_start().starts_with(STOPPED) => {
                Row::Note { text: "답을 멈췄어요", error: false }
            }
            Role::User => Row::Mine(&m.text, 0),
            _ => Row::Answer { text: &m.text, last: false },
        };
        let cards = std::mem::take(cards);
        out.push(Placed { key: Key::Past(m.id), row, cut: m.truncated.then_some(m.id), cards });
    }
    for (item, cards) in view.items.iter().zip(&mut slots[messages.len()..]) {
        let cards = std::mem::take(cards);
        let row = match (&item.body, out.last_mut()) {
            (Body::Sent { text, by_runwick: false, images }, _) => Some(Row::Mine(text, *images)),
            (Body::Sent { text, by_runwick: true, .. }, _) => Some(Row::Relayed(text)),
            (Body::Answer { text }, _) if text.trim().is_empty() => None,
            (Body::Answer { text }, _) => Some(Row::Answer { text, last: false }),
            (Body::Step { title, detail, output, state }, above) => {
                let step = Step { title, detail, output, state: *state, asked: None };
                match above {
                    // Cards of the turn stand below all of its steps, never between them.
                    Some(Placed { row: Row::Steps(steps), cards, .. }) if cards.is_empty() => {
                        steps.push(step);
                        None
                    }
                    _ => Some(Row::Steps(vec![step])),
                }
            }
            // What waits stands above the box to write in.
            (Body::Ask(Ask { end: None, .. }), _) => None,
            (Body::Ask(ask), above) => {
                let step = above.and_then(|p| if let Row::Steps(steps) = &mut p.row { steps.last_mut() } else { None });
                match step.filter(|s| ask.questions.is_empty() && s.asked.is_none() && s.title == ask.title) {
                    Some(step) => {
                        step.asked = ask.end;
                        None
                    }
                    None => Some(Row::Asked(ask)),
                }
            }
            (Body::Note { text, error }, _) => Some(Row::Note { text, error: *error }),
        };
        match (row, out.last_mut()) {
            (Some(row), _) => out.push(Placed { key: Key::Item(item.id), row, cut: None, cards }),
            (None, Some(above)) => above.cards.extend(cards),
            (None, None) => {}
        }
    }
    let idle = view.turn == Turn::Idle;
    for i in 0..out.len() {
        let ends = out.get(i + 1).map_or(idle, |next| matches!(next.row, Row::Mine(..) | Row::Relayed(_)));
        if let Row::Answer { last, .. } = &mut out[i].row {
            *last = ends;
        }
    }
    (before, out)
}

impl Placed<'_> {
    /// Changes whenever the row may have another height.
    fn version(&self, width: f32, open: bool) -> u64 {
        let mut h = DefaultHasher::new();
        (width.to_bits(), open).hash(&mut h);
        match &self.row {
            Row::Mine(t, images) => (t.len(), images).hash(&mut h),
            Row::Relayed(t) => t.len().hash(&mut h),
            Row::Answer { text, last } => (text.len(), last).hash(&mut h),
            Row::Steps(steps) => {
                for s in steps {
                    let asked = s.asked.map(|end| end as u8);
                    (s.title.len(), s.detail.len(), s.output.len(), s.state as u8, asked).hash(&mut h);
                }
            }
            Row::Asked(ask) => ask.chosen.hash(&mut h),
            Row::Note { text, .. } => text.len().hash(&mut h),
        }
        h.finish()
    }
}

pub fn show(app: &mut App, ui: &mut egui::Ui, rect: Rect, conv: &SessionInfo, all: &[Card], chat: &mut Chat) {
    let id = conv.session.id;
    let Chat { view, past, rows: memory, sending, to_end, draft, place, wants_focus, .. } = chat;
    let Some(view) = view.as_ref() else { return };
    past.update(app, id, view.since);
    if memory.epoch != view.epoch {
        // The same numbers name other items now.
        let saved = |key: &Key| matches!(key, Key::Past(_));
        memory.heights.retain(|key, _| saved(key));
        memory.open.retain(saved);
        memory.epoch = view.epoch;
    }
    let (before, list) = rows(past, view, all);
    if list.is_empty() && sending.is_none() && view.turn == Turn::Idle {
        if past.unknown() {
            note(ui, rect, "대화를 불러오는 중…");
        } else if let Some(failed) = &past.failed {
            note(ui, rect, &format!("이전 대화를 불러오지 못했어요: {failed}"));
        } else {
            *wants_focus |= greet(ui, rect, *place, draft);
        }
        return;
    }
    let jump = std::mem::take(to_end);
    let mut area = egui::ScrollArea::vertical().id_salt(id).stick_to_bottom(true).auto_shrink([false, false]);
    if let Some(offset) = memory.scroll.take() {
        area = area.vertical_scroll_offset(offset);
    }
    let mut again = false;
    let drawn = area.show(ui, |ui| {
        let width = (ui.available_width() - 2.0 * SIDE).clamp(1.0, WIDEST);
        let left = ui.max_rect().left() + ((ui.available_width() - width) / 2.0).max(SIDE);
        let top = ui.cursor().top();
        let column = Rect::from_min_size(pos2(left, top), vec2(width, ui.available_height()));
        let shown = ui.clip_rect().expand2(vec2(0.0, MARGIN));
        let column = ui.scope_builder(UiBuilder::new().max_rect(column), |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.set_width(width);
            ui.add_space(14.0);
            if past.has_older() {
                again = older(ui, past);
            }
            inline::show(app, ui, &before, all);
            for placed in &list {
                let open = memory.open.contains(&placed.key);
                let version = placed.version(width, open);
                let known = memory.heights.get(&placed.key).filter(|(v, _)| *v == version).map(|(_, h)| *h);
                let at = ui.cursor().top();
                if let Some(h) = known
                    && (at + h < shown.top() || at > shown.bottom())
                {
                    ui.allocate_exact_size(vec2(width, h), Sense::hover());
                } else {
                    let mut toggled = false;
                    ui.push_id(placed.key, |ui| toggled = row(app, ui, conv, placed, open));
                    memory.heights.insert(placed.key, (version, ui.cursor().top() - at));
                    if toggled && !memory.open.remove(&placed.key) {
                        memory.open.insert(placed.key);
                    }
                }
                inline::show(app, ui, &placed.cards, all);
            }
            if let Some(sending) = sending.as_ref() {
                mine(ui, &sending.text, sending.images.len() as u32, true);
            }
            let doing = match (view.turn, sending.is_some()) {
                (_, true) if !view.running => format!("{}를 시작하는 중…", conv.session.tool.label()),
                (_, true) => "보내는 중…".into(),
                (Turn::Stopping, _) => "멈추는 중…".into(),
                (Turn::Working, _) if thinks(view) => "생각하는 중…".into(),
                _ => String::new(),
            };
            if !doing.is_empty() {
                working(ui, &doing);
            }
            ui.add_space(18.0);
            if jump {
                ui.scroll_to_cursor_animation(Some(Align::Max), egui::style::ScrollAnimation::none());
            }
        });
        let used = column.response.rect;
        ui.advance_cursor_after_rect(Rect::from_min_max(pos2(ui.max_rect().left(), top), used.max));
    });
    let (offset, high) = (drawn.state.clamped_offset().y, drawn.content_size.y);
    let rest = high - drawn.inner_rect.height() - offset;

    // Older messages came in above: what the person reads stays where it is.
    let first = list.first().map(|p| p.key);
    if let Some((key, before)) = memory.first
        && first != Some(key)
        && list.iter().any(|p| p.key == key)
        && rest > 1.0
        && high > before
    {
        memory.scroll = Some(offset + high - before);
        ui.ctx().request_discard("older messages above");
    }
    memory.first = first.map(|key| (key, high));
    drop(list);
    if again || (offset < NEAR_TOP && past.failed.is_none()) {
        past.read_older(app, id);
    }
    if rest > 60.0 {
        let at = Rect::from_center_size(pos2(rect.center().x, rect.bottom() - 26.0), Vec2::splat(30.0));
        ui.painter().circle_filled(at.center(), 16.0, c::line_strong());
        *to_end |= composer::round_button(ui, at, "assistant:chat:latest", icons::ARROW_DOWN, "맨 아래로", true, false);
    }
}

/// Nothing on screen says yet that the AI is at work.
fn thinks(view: &ChatView) -> bool {
    !view.items.last().is_some_and(|i| match &i.body {
        Body::Answer { text } => !text.trim().is_empty(),
        Body::Step { state, .. } => *state == StepState::Running,
        Body::Ask(ask) => ask.end.is_none(),
        _ => false,
    })
}

fn note(ui: &mut egui::Ui, rect: Rect, text: &str) {
    ui.scope_builder(UiBuilder::new().max_rect(rect.shrink(SIDE)), |ui| {
        ui.add(Label::new(RichText::new(text).font(font(ty::BODY)).color(c::text_3())).wrap());
    });
}

/// A conversation in which nothing was said yet. True when an idea was put into the box.
fn greet(ui: &mut egui::Ui, rect: Rect, place: Place, draft: &mut String) -> bool {
    let mut taken = false;
    let at = Rect::from_center_size(rect.center(), vec2(rect.width() - 2.0 * SIDE, 190.0_f32.min(rect.height())));
    ui.scope_builder(UiBuilder::new().max_rect(at).layout(egui::Layout::top_down(Align::Center)), |ui| {
        ui.spacing_mut().item_spacing.y = 8.0;
        ui.label(icon(icons::BOT, 26.0, c::text_3()));
        ui.label(RichText::new("무엇을 도와드릴까요?").font(semibold(18.0)).color(c::text_strong()));
        ui.add_space(6.0);
        // They are about operating Runwick.
        let ideas = if place == Place::Assistant { &IDEAS[..] } else { &[] };
        for idea in ideas {
            if chip(ui, idea).clicked() {
                *draft = (*idea).into();
                taken = true;
            }
        }
    });
    taken
}

/// The line above the oldest message. True to read again after a failure.
fn older(ui: &mut egui::Ui, past: &Past) -> bool {
    let mut again = false;
    ui.vertical_centered(|ui| {
        ui.set_height(32.0);
        match &past.failed {
            Some(_) if !past.reading() => {
                let button = chip(ui, "이전 대화를 불러오지 못했어요 · 다시 시도");
                again = button.clicked();
            }
            _ => _ = ui.label(RichText::new("이전 대화를 불러오는 중…").font(font(ty::SMALL)).color(c::text_3())),
        }
    });
    again
}

/// Draw a row. True when the person opened or closed it.
fn row(app: &mut App, ui: &mut egui::Ui, conv: &SessionInfo, placed: &Placed, open: bool) -> bool {
    let mut toggled = false;
    match &placed.row {
        Row::Mine(text, images) => mine(ui, text, *images, false),
        Row::Relayed(text) => {
            toggled = fold(ui, open, None, "Runwick이 전한 메시지", "");
            if open {
                boxed(ui, "relayed", text, font(13.0), c::text_2());
            }
        }
        Row::Answer { text, last } => answer(app, ui, conv, text, *last),
        Row::Steps(steps) => toggled = self::steps(ui, steps, open),
        Row::Asked(ask) => asked(ui, conv.session.tool, ask),
        Row::Note { text, error } => {
            let (glyph, color) = if *error { (icons::TRIANGLE_ALERT, c::yellow()) } else { (icons::INFO, c::text_3()) };
            line(ui, glyph, color, text, if *error { c::text() } else { c::text_3() });
        }
    }
    if let Some(message) = placed.cut {
        let button = chip(ui, "긴 메시지라 앞부분만 보여요 · 전문 열기");
        if button.clicked() {
            let kind = TabKind::Record { host: HostKey::Local, anchor: Anchor::Message { id: message } };
            crate::shell::actions::open_center_tab(app, kind);
        }
        ui.add_space(10.0);
    }
    toggled
}

/// What the person said. `faint`: it is on its way.
fn mine(ui: &mut egui::Ui, text: &str, images: u32, faint: bool) {
    let pad = vec2(14.0, 9.0);
    let width = ui.available_width();
    let color = if faint { c::text_3() } else { c::text_strong() };
    let room = (width * 0.82 - 2.0 * pad.x).max(1.0);
    let galley = ui.painter().layout(text.trim_end().to_string(), font(14.0), color, room);
    let size = galley.size() + 2.0 * pad;
    ui.add_space(10.0);
    if images > 0 {
        let (line, _) = ui.allocate_exact_size(vec2(width, 20.0), Sense::hover());
        let words = format!("이미지 {images}장");
        ui.painter().text(line.right_top() - vec2(4.0, 0.0), Align2::RIGHT_TOP, words, font(ty::SMALL), c::text_3());
        if text.trim().is_empty() {
            ui.add_space(8.0);
            return;
        }
    }
    let (row, _) = ui.allocate_exact_size(vec2(width, size.y), Sense::hover());
    let bubble = Align2::RIGHT_TOP.anchor_size(row.right_top(), size);
    ui.painter().rect_filled(bubble, CornerRadius::same(13), c::control());
    let inner = UiBuilder::new().max_rect(bubble.shrink2(pad)).id_salt("mine");
    ui.new_child(inner).add(Label::new(galley).selectable(true));
    ui.add_space(14.0);
}

fn answer(app: &mut App, ui: &mut egui::Ui, conv: &SessionInfo, text: &str, last: bool) {
    ui.scope(|ui| markdown::show(ui, text));
    if last {
        let workspace = WsKey { host: HostKey::Local, id: conv.session.workspace_id };
        let id = ui.scope_id().with("files");
        ui.add_space(6.0);
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            artifacts::show(app, ui, workspace, text, Some(&conv.session.cwd), false, id);
        });
        ui.add_space(4.0);
        let (line, _) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
        let at = Rect::from_min_size(line.min - vec2(5.0, 0.0), Vec2::splat(24.0));
        markdown::copy_button(ui, at, text, "답변 복사");
    }
    ui.add_space(10.0);
}

/// What the AI did between two texts.
fn steps(ui: &mut egui::Ui, steps: &[Step], open: bool) -> bool {
    let declined = |s: &&Step| s.asked == Some(AskEnd::Denied);
    let failed = |s: &&Step| s.state == StepState::Failed && !declined(s);
    let running = steps.iter().find(|s| s.state == StepState::Running);
    let last = steps.last().map_or("", |s| s.title);
    let title = match (running, steps.len()) {
        (Some(s), _) => s.title.to_string(),
        (None, 1) => last.to_string(),
        (None, n) => format!("작업 {n}개 · {last}"),
    };
    let state = if running.is_some() {
        StepState::Running
    } else if steps.iter().all(|s| s.state == StepState::Failed) {
        StepState::Failed
    } else {
        StepState::Done
    };
    let more = if let [step] = steps {
        answered(step).to_string()
    } else {
        let count = |n: usize, what: &str| (n > 0).then(|| format!("{what} {n}개"));
        let counts =
            [count(steps.iter().filter(declined).count(), "거절"), count(steps.iter().filter(failed).count(), "실패")];
        counts.into_iter().flatten().collect::<Vec<_>>().join(" · ")
    };
    let toggled = fold(ui, open, Some(state), &title, &more);
    if open {
        for (n, step) in steps.iter().enumerate() {
            ui.push_id(n, |ui| {
                if steps.len() > 1 {
                    let (glyph, color) = mark(step.state);
                    let asked = answered(step);
                    let title = if asked.is_empty() { step.title.into() } else { format!("{} · {asked}", step.title) };
                    line(ui, glyph, color, &title, c::text_2());
                }
                boxed(ui, "detail", step.detail, mono(12.0), c::text());
                boxed(ui, "output", step.output, mono(12.0), c::text_3());
            });
        }
    }
    ui.add_space(8.0);
    toggled
}

/// What the person said to a step that asked first.
fn answered(step: &Step) -> &'static str {
    match step.asked {
        Some(AskEnd::Allowed) => "허용함",
        Some(AskEnd::Denied) => "거절함",
        Some(AskEnd::Answered | AskEnd::Gone) | None => "",
    }
}

fn mark(state: StepState) -> (&'static str, egui::Color32) {
    match state {
        StepState::Running => (icons::LOADER_CIRCLE, c::sky()),
        StepState::Done => (icons::CHECK, c::text_3()),
        StepState::Failed => (icons::X, c::rose()),
    }
}

/// One line that opens. True when it was pressed.
fn fold(ui: &mut egui::Ui, open: bool, state: Option<StepState>, title: &str, more: &str) -> bool {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::click());
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, open, title));
    let hot = response.hovered() || response.has_focus();
    if hot {
        ui.painter().rect_filled(rect.expand2(vec2(6.0, 0.0)), CornerRadius::same(6), c::row());
    }
    let ink = if hot { c::text() } else { c::text_2() };
    let cy = rect.center().y;
    let chevron = if open { icons::CHEVRON_DOWN } else { icons::CHEVRON_RIGHT };
    ui.painter().text(pos2(rect.left() + 6.0, cy), Align2::CENTER_CENTER, chevron, icon_font(13.0), c::text_3());
    let mut x = rect.left() + 20.0;
    if let Some(state) = state {
        if state == StepState::Running {
            widgets::dot(ui, pos2(x + 5.0, cy), c::sky(), true, 3.5);
        } else {
            let (glyph, color) = mark(state);
            ui.painter().text(pos2(x + 5.0, cy), Align2::CENTER_CENTER, glyph, icon_font(12.0), color);
        }
        x += 18.0;
    }
    let mut right = rect.right();
    if !more.is_empty() {
        let drawn = ui.painter().text(pos2(right, cy), Align2::RIGHT_CENTER, more, font(ty::SMALL), c::text_3());
        right = drawn.left() - 8.0;
    }
    let text = Rect::from_min_max(pos2(x, rect.top()), pos2(right, rect.bottom()));
    widgets::paint_clipped(ui, text, title, font(13.0), ink, true);
    theme::focus_ring(ui, &response, CornerRadius::same(6));
    response.clicked()
}

/// A text in a box of its own, which scrolls when it is long. Nothing without a text.
fn boxed(ui: &mut egui::Ui, name: &str, text: &str, font: egui::FontId, color: egui::Color32) {
    let text = text.trim_end();
    if text.is_empty() {
        return;
    }
    Frame::new()
        .outer_margin(Margin { left: 20, right: 0, top: 2, bottom: 6 })
        .inner_margin(Margin::symmetric(10, 8))
        .fill(c::panel())
        .stroke(Stroke::new(1.0, c::line()))
        .corner_radius(theme::size::RADIUS)
        .show(ui, |ui| {
            let area = egui::ScrollArea::vertical().id_salt(name).max_height(DETAIL).auto_shrink([false, true]);
            area.show(ui, |ui| {
                ui.add(Label::new(RichText::new(text).font(font).color(color)).selectable(true).wrap());
            });
        });
}

/// A mark and a text that may take several lines.
fn line(ui: &mut egui::Ui, glyph: &str, color: egui::Color32, text: &str, ink: egui::Color32) {
    ui.add_space(4.0);
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        ui.add_space(20.0 - 8.0);
        let (at, _) = ui.allocate_exact_size(Vec2::splat(12.0), Sense::hover());
        let center = at.center() + vec2(0.0, 3.0);
        ui.painter().text(center, Align2::CENTER_CENTER, glyph, icon_font(12.0), color);
        ui.add(Label::new(RichText::new(text).font(font(13.0)).color(ink)).selectable(true).wrap());
    });
    ui.add_space(6.0);
}

/// What became of a question, in one line.
fn asked(ui: &mut egui::Ui, tool: Tool, ask: &Ask) {
    let (glyph, color, what) = match ask.end {
        Some(AskEnd::Allowed) => (icons::CHECK, c::mint(), "허용했어요"),
        Some(AskEnd::Denied) if ask.questions.is_empty() => (icons::BAN, c::text_3(), "거절했어요"),
        Some(AskEnd::Denied) => (icons::BAN, c::text_3(), "답하지 않았어요"),
        Some(AskEnd::Answered) => (icons::CHECK, c::mint(), "답했어요"),
        Some(AskEnd::Gone) | None => (icons::TIMER_OFF, c::text_3(), "답하기 전에 끝났어요"),
    };
    let name = ask.questions.first().map_or(ask.title.as_str(), |q| q.text.as_str());
    let name = if name.is_empty() { tool.label() } else { name };
    line(ui, glyph, color, &format!("{what} · {name}"), c::text_3());
    for (question, chosen) in ask.questions.iter().zip(&ask.chosen) {
        let text = match ask.questions.len() {
            1 => chosen.join(", "),
            _ => format!("{} — {}", question.text, chosen.join(", ")),
        };
        mine(ui, &text, 0, false);
    }
}

fn working(ui: &mut egui::Ui, text: &str) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::hover());
    widgets::dot(ui, pos2(rect.left() + 6.0, rect.center().y), c::ember(), true, 4.0);
    let at = pos2(rect.left() + 20.0, rect.center().y);
    ui.painter().text(at, Align2::LEFT_CENTER, text, medium(13.0), c::text_2());
    verify::target("assistant:chat:working", rect);
}
