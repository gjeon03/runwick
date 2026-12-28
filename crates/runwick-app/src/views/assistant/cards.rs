//! The strip of cards under the assistant's terminal (docs/assistant.md §8.1–8.2): what the
//! assistant did in the conversation the tab shows, and what it asks the person to allow.
//!
//! - Cards that wait for the person stay on top. Under them come the newest three others; the
//!   newest list of places shows its places. `모두 보기` grows the strip to half the tab and
//!   lists them all. The strip takes its room below the terminal ([`super::card_area`]).
//! - A waiting card shows its whole text, never shortened. [허용] works only once all of it was
//!   on screen (the strip expanded and scrolled to its end where it does not fit), not under a
//!   layer of the window drawn over the strip (a toast, a menu, a dialog), and only after the card
//!   stood still on screen, with no such layer over [허용], for a moment, so that a click meant for
//!   something else allows nothing.
//! - A card waits only in its own conversation's strip. While a conversation of this computer
//!   asks and its strip is not in sight, the title bar's assistant button has a dot, the
//!   conversation is marked in `이전 대화`, and the button (and ⌘J) shows it ([`unseen`]).
//! - Every text goes through [`text`] before it is laid out: no character is drawn as nothing.
//! - The host decides. The buttons call `assistant.decide` and `assistant.undo` and show what it
//!   answers; the cards are read again whenever the host reports a change of its `assistant`
//!   topic. [멈추기] on a place goes through the window's own stop confirmation.
//!
//! - While the tab shows the dialogue, the strip keeps only the cards that wait; the others
//!   stand below the answers they belong to ([`inline`]).
//!
//! Verification names: `assistant:card:<n>:{allow,deny,move,undo,expand}` for the n-th card from
//! the top (from 0), `assistant:card:<n>:{move,stop}:<i>` for its i-th place, and
//! `assistant:cards:all` for `모두 보기` and `접기`. In the dialogue a card's names start with
//! `assistant:inline:<id>`, and `:more` is its `더 보기`.

pub mod inline;
mod text;

use crate::App;
use crate::client::HostKey;
use crate::icons;
use crate::shell::data;
use crate::state::{Page, RightPanel};
use crate::terminal::verify;
use crate::theme::{c, font, icon_font, medium, mono};
use egui::text::TextWrapping;
use egui::{Align2, Color32, CornerRadius, FontId, LayerId, Pos2, Rect, Sense, Stroke, UiBuilder, Vec2};
use runwick_core::api::assistant::{
    AssistantCards, AssistantDecide, AssistantUndo, Card, CardKind, CardStatus, CardTarget, Decide,
};
use runwick_core::api::chat::{Answer, Ask, ChatAnswer};
use runwick_core::api::projects::ById;
use runwick_core::api::sessions::{SessionId, SessionInfo, SessionsGet, Tool};
use runwick_core::rpc::{RpcError, codes, topic};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use uuid::Uuid;

/// Room above and below the cards.
const PAD: f32 = 6.0;
/// A card in one line.
const ROW: f32 = 30.0;
/// The line under a card that says why nothing (or not all) was done.
const REASON: f32 = 16.0;
/// A place in a list of places.
const ITEM: f32 = 26.0;
/// A waiting card while the strip is collapsed, and the part of it that shows the text.
const WAITING: f32 = 124.0;
const WAITING_TEXT: f32 = 68.0;
/// What a question takes besides its text: the line with the buttons, and the room around.
const AROUND: f32 = WAITING - WAITING_TEXT;
/// `모두 보기` / `접기`.
const FOOT: f32 = 26.0;
/// Cards shown under the waiting ones while collapsed, and places of a list.
const RECENT: usize = 3;
const PLACES: usize = 3;
/// How long a waiting card stands still, with nothing over [허용], before [허용] works.
const SETTLE: f64 = 0.6;
const BUTTON_H: f32 = 22.0;
/// The label of [허용], the first button from the right of a waiting card's head.
const ALLOW: &str = "허용";

/// What the strip remembers between frames.
#[derive(Default)]
pub struct Strip {
    /// `모두 보기` (or a waiting card's `펼치기`): half the tab, every card in full.
    pub(crate) expanded: bool,
    /// The waiting card whose `펼치기` expanded the strip: it collapses when that one is answered.
    expanded_for: Option<Uuid>,
    /// Waiting cards whose whole text was on screen: for each, the parts of its text (from its
    /// top, for the height it has) that were, until they make up all of it.
    read: HashMap<Uuid, Seen>,
    /// What of each waiting card's text was on screen in the last frame it was drawn: it counts
    /// as read only after that frame, less what the layers drawn over the strip covered.
    views: HashMap<Uuid, View>,
    /// Where each waiting card was drawn, and since when it stands there.
    still: HashMap<Uuid, Still>,
    /// Cards with an answer or an undo on its way to the host. An answer is kept while the
    /// card waits, an undo while it can be undone (until the card read again shows the change).
    busy: HashMap<Uuid, Pending>,
    /// The CLI's question that waits, and how high its whole text was when it was last drawn.
    asked: Option<(Uuid, f32)>,
    /// Lists in the dialogue that show all their places.
    open: HashSet<Uuid>,
    texts: text::Memo,
    /// The buttons drawn in the last frame (tests).
    #[cfg(test)]
    pub(crate) drawn: Vec<Drawn>,
}

/// A button of the strip as drawn: its verification name, where, and whether it can be pressed.
#[cfg(test)]
#[derive(Debug, Clone)]
pub(crate) struct Drawn {
    pub name: String,
    pub rect: Rect,
    pub enabled: bool,
}

/// The parts of a text that were on screen, merged, for the height the text had then (laid out
/// again at another width, it starts over).
#[derive(Default)]
struct Seen {
    height: f32,
    parts: Vec<(f32, f32)>,
}

impl Seen {
    fn add(&mut self, height: f32, from: f32, to: f32) {
        if (self.height - height).abs() > 0.5 {
            *self = Seen { height, parts: Vec::new() };
        }
        let (from, to) = (from.max(0.0), to.min(height));
        // A range with none of the text in it (below a short text in its box, under a tooltip
        // over the rest) is nothing seen. Kept, it would stand apart from every other part for
        // good, so that `all` never holds again, or carry the merge on over a part not seen.
        if to <= from {
            return;
        }
        self.parts.push((from, to));
        self.parts.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut merged: Vec<(f32, f32)> = Vec::new();
        for (a, b) in self.parts.drain(..) {
            match merged.last_mut() {
                Some(last) if a <= last.1 + 0.5 => last.1 = last.1.max(b),
                _ => merged.push((a, b)),
            }
        }
        self.parts = merged;
    }

    /// The part from `from` to `to` of a text this high was on screen, or holds none of the text.
    fn has(&self, height: f32, from: f32, to: f32) -> bool {
        let (from, to) = (from.max(0.0), to.min(height));
        to <= from
            || (self.height - height).abs() <= 0.5 && self.parts.iter().any(|(a, b)| *a <= from + 0.5 && *b >= to - 0.5)
    }

    /// Every part of a text this high was on screen.
    fn all(&self, height: f32) -> bool {
        (self.height - height).abs() <= 0.5
            && matches!(self.parts.as_slice(), [(a, b)] if *a <= 0.5 && *b >= height - 0.5)
    }
}

/// The part of a waiting card's text box that was on screen, in frame `frame`.
struct View {
    frame: u64,
    rect: Rect,
    text_top: f32,
    height: f32,
}

/// Where a waiting card stood (its whole rect), since when, and in which frame it was last drawn.
struct Still {
    at: Rect,
    since: f64,
    frame: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pending {
    Answer,
    Undo,
}

/// A permission the CLI of a chat asks for. It stands above the cards, its text always whole, and
/// the same rules as for a waiting card decide when [허용] works.
#[derive(Clone, Copy)]
pub struct Asked<'a> {
    pub session: SessionId,
    pub tool: Tool,
    pub ask: &'a Ask,
}

/// What a question in the strip shows.
struct Question<'a> {
    id: Uuid,
    kind: &'a str,
    summary: &'a str,
    detail: Option<&'a str>,
    /// The whole text is laid out, however high.
    whole: bool,
    /// Offers to allow it from now on.
    always: bool,
}

enum Reply {
    Allow,
    Always,
    Deny,
    Expand,
}

/// What the person pressed.
enum Act {
    Decide(Uuid, bool),
    Answer(ChatAnswer),
    Undo(Uuid),
    Go(CardTarget),
    Stop(SessionId),
    /// Expand the strip; for a waiting card's `펼치기`, that card.
    Expand(Option<Uuid>),
    Collapse,
    /// Show all places of a list in the dialogue, or only its first ones again.
    More(Uuid),
}

/// What the strip shows, top to bottom.
enum Entry<'a> {
    Waiting(&'a Card),
    Row(&'a Card),
    /// A list of places and how many of them are shown.
    Places(&'a Card, usize),
}

struct Plan<'a> {
    entries: Vec<Entry<'a>>,
    /// Cards and places left out while collapsed.
    hidden: usize,
}

/// Waiting cards first, then the newest others: three while collapsed, all when expanded. Only
/// the newest list of places counts.
fn plan(cards: &[Card], expanded: bool) -> Plan<'_> {
    let mut entries: Vec<Entry> =
        cards.iter().filter(|c| c.status == CardStatus::Waiting).map(Entry::Waiting).collect();
    let mut listed = false;
    let others: Vec<&Card> = cards
        .iter()
        .filter(|c| c.status != CardStatus::Waiting)
        .filter(|c| c.kind != CardKind::Results || !std::mem::replace(&mut listed, true))
        .collect();
    let shown = if expanded { others.len() } else { others.len().min(RECENT) };
    let mut hidden = others.len() - shown;
    for card in &others[..shown] {
        entries.push(if card.kind == CardKind::Results {
            let places = if expanded { card.items.len() } else { card.items.len().min(PLACES) };
            hidden += card.items.len() - places;
            Entry::Places(card, places)
        } else {
            Entry::Row(card)
        });
    }
    Plan { entries, hidden }
}

/// The cards of `conv`, newest first. A record from another computer has none here.
pub fn of(app: &mut App, conv: &SessionInfo) -> Arc<Vec<Card>> {
    if conv.session.origin_device.is_some() {
        return Arc::default();
    }
    app.hub.query::<AssistantCards>(HostKey::Local, &ById { id: conv.session.id }).data.unwrap_or_default()
}

pub fn expanded(app: &App) -> bool {
    app.feat.assistant.strip.expanded
}

/// How high the strip wants to be: 0 without cards. Expanded with a waiting card, as high as it
/// may be (the whole text needs the room); [`super::card_area`] gives it at most half the tab.
pub fn strip_height(cards: &[Card], expanded: bool) -> f32 {
    let plan = plan(cards, expanded);
    if plan.entries.is_empty() {
        return 0.0;
    }
    let cards: f32 = plan
        .entries
        .iter()
        .map(|e| match e {
            Entry::Waiting(_) if expanded => f32::INFINITY,
            Entry::Waiting(_) => WAITING,
            Entry::Row(card) => ROW + if reason(card).is_some() { REASON } else { 0.0 },
            Entry::Places(_, places) => ROW + *places as f32 * ITEM,
        })
        .sum();
    let foot = if plan.hidden > 0 || expanded { FOOT } else { 0.0 };
    PAD * 2.0 + cards + foot
}

/// The answer to a question did not reach the host: its buttons work again.
pub fn not_sent(strip: &mut Strip, ask: Uuid) {
    strip.busy.remove(&ask);
}

/// [`strip_height`] with the CLI's question on top.
pub fn height(app: &App, cards: &[Card], asked: Option<Asked>) -> f32 {
    let strip = &app.feat.assistant.strip;
    let cards = strip_height(cards, strip.expanded);
    let Some(asked) = asked else { return cards };
    let text = strip.asked.filter(|(id, _)| *id == asked.ask.id).map_or(WAITING_TEXT, |(_, h)| h);
    text + AROUND + if cards > 0.0 { cards } else { PAD * 2.0 }
}

/// This computer's conversations with a card that waits for the person: the one the tab shows,
/// then the others that run (only a running conversation can ask), newest first.
pub fn asking(app: &mut App) -> Vec<SessionId> {
    let list = super::conversations(app).data.map(|s| s.conversations.clone()).unwrap_or_default();
    let shown = super::shown(app);
    let shown_id = shown.as_ref().map(|s| s.session.id);
    let others: Vec<SessionInfo> = list
        .into_iter()
        .filter(|c| Some(c.session.id) != shown_id && c.session.origin_device.is_none())
        .filter(|c| data::status(&c.session, data::live_of(app, HostKey::Local, c).as_ref()).alive)
        .collect();
    shown
        .into_iter()
        .chain(others)
        .filter(|conv| of(app, conv).iter().any(|c| c.status == CardStatus::Waiting))
        .map(|conv| conv.session.id)
        .collect()
}

/// The first conversation of [`asking`] whose strip is not in sight: the tab is not shown, or
/// it shows another conversation.
pub fn unseen(app: &mut App) -> Option<SessionId> {
    let open = app.ui.page == Page::Work && app.ui.right == Some(RightPanel::Assistant);
    let shown = super::shown(app).map(|s| s.session.id);
    asking(app).into_iter().find(|id| !open || Some(*id) != shown)
}

/// Once a frame, before any of the conversation's `cards` is drawn: forget what is over. `asked`
/// is the CLI's question that waits.
pub fn begin(app: &mut App, cards: &[Card], asked: Option<Uuid>) {
    let st = &mut app.feat.assistant.strip;
    #[cfg(test)]
    st.drawn.clear();
    st.texts.next_frame();
    let waiting: HashSet<Uuid> =
        cards.iter().filter(|c| c.status == CardStatus::Waiting).map(|c| c.id).chain(asked).collect();
    st.asked = asked.map(|id| st.asked.filter(|(known, _)| *known == id).unwrap_or((id, WAITING_TEXT)));
    st.read.retain(|id, _| waiting.contains(id));
    st.views.retain(|id, _| waiting.contains(id));
    st.still.retain(|id, _| waiting.contains(id));
    st.busy.retain(|id, pending| {
        Some(*id) == asked
            || cards.iter().any(|c| {
                c.id == *id
                    && match pending {
                        Pending::Answer => c.status == CardStatus::Waiting,
                        Pending::Undo => c.can_undo,
                    }
            })
    });
    st.open.retain(|id| cards.iter().any(|c| c.id == *id));
    if st.expanded_for.is_some_and(|id| !waiting.contains(&id)) {
        (st.expanded, st.expanded_for) = (false, None);
    }
}

/// Draw the strip in `rect` (from [`super::card_area`]) and carry out what was pressed.
pub fn show(app: &mut App, ui: &mut egui::Ui, rect: Rect, cards: &[Card], asked: Option<Asked>) {
    let now = ui.input(|i| i.time);
    let expanded = expanded(app);
    let plan = plan(cards, expanded);
    let mut acts = Vec::new();
    let conversation = cards.first().map(|c| c.assistant_id).or(asked.map(|a| a.session));
    let mut child = ui.new_child(UiBuilder::new().max_rect(rect).id_salt(("assistant-cards", conversation)));
    // Nothing of the strip is drawn outside it, over the terminal.
    child.set_clip_rect(rect.intersect(ui.clip_rect()));
    child.painter().rect_filled(rect, CornerRadius::ZERO, c::panel());
    child.painter().hline(rect.x_range(), rect.top() + 0.5, Stroke::new(1.0, c::line()));
    egui::ScrollArea::vertical().auto_shrink([false, false]).max_height(rect.height()).show(&mut child, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        ui.add_space(PAD);
        if let Some(asked) = asked {
            permission(app, ui, asked, now, &mut acts);
        }
        for (n, entry) in plan.entries.iter().enumerate() {
            match entry {
                Entry::Waiting(card) => {
                    let question = Question {
                        id: card.id,
                        kind: kind_label(card.kind),
                        summary: &card.summary,
                        detail: card.detail.as_deref(),
                        whole: expanded,
                        always: false,
                    };
                    acts.extend(question.show(app, ui, &format!("assistant:card:{n}"), now).map(|reply| match reply {
                        Reply::Allow | Reply::Always => Act::Decide(card.id, true),
                        Reply::Deny => Act::Decide(card.id, false),
                        Reply::Expand => Act::Expand(Some(card.id)),
                    }));
                }
                Entry::Row(card) => row(app, ui, &format!("assistant:card:{n}"), card, &mut acts),
                Entry::Places(card, places) => {
                    list(app, ui, &format!("assistant:card:{n}"), card, *places, &mut acts);
                }
            }
        }
        if plan.hidden > 0 || expanded {
            foot(app, ui, plan.hidden, expanded, &mut acts);
        }
        ui.add_space(PAD);
    });
    for act in acts {
        apply(app, cards, act);
    }
}

fn apply(app: &mut App, cards: &[Card], act: Act) {
    let card = |id: Uuid| cards.iter().find(|c| c.id == id);
    let st = &mut app.feat.assistant.strip;
    match act {
        // Only a card that is waiting on screen, and only once.
        Act::Decide(id, allow) => {
            if card(id).is_some_and(|c| c.status == CardStatus::Waiting) && !st.busy.contains_key(&id) {
                st.busy.insert(id, Pending::Answer);
                app.hub.call::<AssistantDecide>(HostKey::Local, Decide { card_id: id, allow }, move |app, res| {
                    answered(app, id, res);
                });
            }
        }
        Act::Answer(answer) => {
            if st.busy.contains_key(&answer.ask) {
                return;
            }
            st.busy.insert(answer.ask, Pending::Answer);
            super::chat::answer(app, answer);
        }
        Act::Undo(id) => {
            if card(id).is_some_and(|c| c.can_undo) && st.busy.get(&id) != Some(&Pending::Undo) {
                st.busy.insert(id, Pending::Undo);
                app.hub.call::<AssistantUndo>(HostKey::Local, ById { id }, move |app, res| {
                    reply(app, id, Pending::Undo, res, "취소하지 못했어요");
                });
            }
        }
        Act::Go(target) => super::show::go(app, &target),
        Act::Stop(session) => app.shell.modal.ask_stop(HostKey::Local, session),
        Act::Expand(card) => (st.expanded, st.expanded_for) = (true, card),
        Act::Collapse => (st.expanded, st.expanded_for) = (false, None),
        Act::More(id) => {
            if !st.open.remove(&id) {
                st.open.insert(id);
            }
        }
    }
}

/// What the host said to an answer.
fn answered(app: &mut App, card: Uuid, res: Result<Card, RpcError>) {
    reply(app, card, Pending::Answer, res, "답을 보내지 못했어요");
}

/// The cards are read again either way. A card that changed meanwhile (answered elsewhere,
/// expired, no longer undoable) gets the host's own words. After a refusal the buttons work
/// again; after a success they stay off until the card read again shows what changed.
fn reply(app: &mut App, card: Uuid, sent: Pending, res: Result<Card, RpcError>, failed: &str) {
    app.hub.invalidate(HostKey::Local, &[topic::ASSISTANT]);
    let busy = &mut app.feat.assistant.strip.busy;
    if res.is_err() && busy.get(&card) == Some(&sent) {
        busy.remove(&card);
    }
    match res {
        Ok(_) => {}
        Err(e) if e.code == codes::CONFLICT => app.toast_info(&e.message),
        Err(e) => app.toast_error(&format!("{failed}: {}", e.message)),
    }
}

/// The permission the CLI asks for, and why.
fn permission(app: &mut App, ui: &mut egui::Ui, asked: Asked, now: f64, acts: &mut Vec<Act>) {
    let Asked { session, tool, ask } = asked;
    let mut detail = ask.text.clone();
    // For a command the title often is the reason already.
    let reason = ask.reason.clone().filter(|r| !ask.title.contains(r.trim()));
    for (about, text) in [("AI가 적은 이유", &reason), ("[다시 묻지 않기]를 누르면 앞으로 허용", &ask.always)]
    {
        if let Some(text) = text {
            detail.push_str(&format!("\n\n{about}: {text}"));
        }
    }
    let question = Question {
        id: ask.id,
        kind: &format!("{}가 물어요", tool.label()),
        summary: &ask.title,
        detail: Some(detail.trim()).filter(|d| !d.is_empty()),
        whole: true,
        always: ask.always.is_some(),
    };
    let answer = match question.show(app, ui, "assistant:ask", now) {
        Some(Reply::Allow) => Answer::Allow,
        Some(Reply::Always) => Answer::AllowAlways,
        Some(Reply::Deny) => Answer::Deny,
        Some(Reply::Expand) | None => return,
    };
    acts.push(Act::Answer(ChatAnswer { session_id: session, ask: ask.id, answer }));
}

impl Question<'_> {
    /// Draw it and say what was pressed. Its buttons are called `name:<button>`.
    fn show(&self, app: &mut App, ui: &mut egui::Ui, name: &str, now: f64) -> Option<Reply> {
        let mut reply = None;
        let ctx = ui.ctx().clone();
        let width = ui.available_width();
        let inner = width - 24.0 - 20.0;
        let st = &mut app.feat.assistant.strip;
        let wrap = TextWrapping::wrap_at_width(inner);
        let summary = text_job(st, &ctx, self.summary, medium(12.5), c::text_strong(), wrap.clone());
        let spoken = summary.text.clone();
        let summary = ui.painter().layout_job(summary);
        let detail =
            self.detail.map(|d| ui.painter().layout_job(text_job(st, &ctx, d, mono(12.0), c::text_2(), wrap.clone())));
        let full = summary.size().y + detail.as_ref().map_or(0.0, |d| 4.0 + d.size().y);
        if let Some((id, height)) = &mut st.asked
            && *id == self.id
        {
            *height = full;
        }
        let text_h = if self.whole { full } else { WAITING_TEXT };
        let (outer, _) = ui.allocate_exact_size(Vec2::new(width, text_h + AROUND), Sense::hover());
        let frame = outer.shrink2(Vec2::new(12.0, 4.0));
        ui.painter().rect_filled(frame, CornerRadius::same(6), c::ember_bg());
        let head = Rect::from_min_size(frame.min + Vec2::new(10.0, 8.0), Vec2::new(frame.width() - 20.0, BUTTON_H));
        let text = Rect::from_min_size(Pos2::new(head.left(), head.bottom() + 6.0), Vec2::new(inner, text_h));
        let who = ui.interact(frame, ui.scope_id().with(("assistant-card", self.id)), Sense::hover());
        who.widget_info(move || egui::WidgetInfo::labeled(egui::Role::Label, true, format!("확인 대기: {spoken}")));

        // The whole text, or what fits of it while collapsed: what of it is on screen now, inside
        // its box and inside the strip.
        let shown = text.intersect(ui.clip_rect());
        if shown.is_positive() {
            let painter = ui.painter().with_clip_rect(shown);
            painter.galley(text.min, summary.clone(), c::text_strong());
            if let Some(d) = &detail {
                painter.galley(Pos2::new(text.left(), text.top() + summary.size().y + 4.0), d.clone(), c::text_2());
            }
        }
        let fits = full <= text_h + 0.5;
        if !fits {
            fade(ui, Rect::from_min_max(Pos2::new(text.left(), text.bottom() - 12.0), text.max), c::ember_bg());
        }
        // What was on screen counts once its frame is over: then the layers drawn over the strip in
        // that frame (toasts come last) are known.
        let frame_nr = ui.ctx().cumulative_frame_nr();
        if let Some(view) = st.views.remove(&self.id)
            && view.frame + 1 == frame_nr
        {
            let seen = st.read.entry(self.id).or_default();
            for (from, to) in uncovered(ui.ctx(), ui.layer_id(), view.rect) {
                seen.add(view.height, from - view.text_top, to - view.text_top);
            }
        }
        if shown.is_positive() {
            st.views.insert(self.id, View { frame: frame_nr, rect: shown, text_top: text.top(), height: full });
            // A part not seen yet that nothing seems to cover: count it in the next frame even when
            // nothing else asks for one.
            let seen = st.read.get(&self.id);
            if uncovered(ui.ctx(), ui.layer_id(), shown)
                .iter()
                .any(|(from, to)| !seen.is_some_and(|s| s.has(full, from - text.top(), to - text.top())))
            {
                ui.ctx().request_repaint();
            }
        }
        let read = st.read.get(&self.id).is_some_and(|seen| seen.all(full));
        // Standing still: in the same place and size as in the frame before. Back on screen after a
        // frame without it (the tab closed or another in its place), it waits again.
        let still = st.still.entry(self.id).or_insert(Still { at: frame, since: now, frame: frame_nr });
        let moved = (still.at.min - frame.min).length() > 0.5 || (still.at.size() - frame.size()).length() > 0.5;
        // Nothing over [허용] either. A layer over it (a toast, a menu) takes the clicks meant for that
        // layer; the click that closes it, or the second of a double-click, must not land on [허용]
        // as the layer goes. egui counts a layer from the frame it is drawn in to the end of the next
        // one (one drawn after the strip, such as the toasts, only from the next), so every frame in
        // which a layer covered [허용] is seen here in that frame or the one after.
        let (allow_at, _) = place(ui, head.right(), head, ALLOW);
        let covered = uncovered(ui.ctx(), ui.layer_id(), allow_at) != [(allow_at.top(), allow_at.bottom())];
        if moved || covered || frame_nr > still.frame + 1 {
            still.since = now;
        }
        (still.at, still.frame) = (frame, frame_nr);
        let settled = now - still.since >= SETTLE;
        if !settled {
            ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(SETTLE - (now - still.since) + 0.01));
        }
        let busy = st.busy.get(&self.id) == Some(&Pending::Answer);

        let dot = Pos2::new(head.left() + 4.0, head.center().y);
        ui.painter().circle_filled(dot, 3.5, c::ember());
        let x = head.left() + 14.0;
        ui.painter().text(Pos2::new(x, head.center().y), Align2::LEFT_CENTER, "확인 대기", medium(12.0), c::ember());
        let x = x + crate::shell::widgets::text_width(ui, "확인 대기", medium(12.0)) + 8.0;
        ui.painter().text(Pos2::new(x, head.center().y), Align2::LEFT_CENTER, self.kind, font(12.0), c::text_2());

        let mut right = head.right();
        let allow = read && settled && !busy;
        let tip = if !read {
            "끝까지 보여야 허용할 수 있어요"
        } else if busy {
            "보내는 중이에요"
        } else {
            "잠깐 뒤에 누를 수 있어요"
        };
        if button(
            app,
            ui,
            &mut right,
            head,
            (self.id, "allow"),
            format!("{name}:allow"),
            ALLOW,
            true,
            allow,
            "이대로 하게 해요",
            tip,
        ) {
            reply = Some(Reply::Allow);
        }
        if self.always
            && button(
                app,
                ui,
                &mut right,
                head,
                (self.id, "always"),
                format!("{name}:always"),
                "다시 묻지 않기",
                false,
                allow,
                "허용하고 앞으로도 묻지 않아요",
                tip,
            )
        {
            reply = Some(Reply::Always);
        }
        if button(
            app,
            ui,
            &mut right,
            head,
            (self.id, "deny"),
            format!("{name}:deny"),
            "거절",
            false,
            !busy,
            "하지 않게 해요",
            "보내는 중이에요",
        ) {
            reply = Some(Reply::Deny);
        }
        if !self.whole
            && !fits
            && button(
                app,
                ui,
                &mut right,
                head,
                (self.id, "expand"),
                format!("{name}:expand"),
                "펼치기",
                false,
                true,
                "글 전체를 펼쳐 봐요",
                "",
            )
        {
            reply = Some(Reply::Expand);
        }
        reply
    }
}

/// A card that asks nothing: what it is, what happened, where it leads. Its buttons are called
/// `name:<button>`.
fn row(app: &mut App, ui: &mut egui::Ui, name: &str, card: &Card, acts: &mut Vec<Act>) {
    let ctx = ui.ctx().clone();
    let why = reason(card);
    let width = ui.available_width();
    let height = ROW + if why.is_some() { REASON } else { 0.0 };
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    let line = Rect::from_min_size(rect.min, Vec2::new(width, ROW));
    let cy = line.center().y;
    let (glyph, color) = status_mark(card.status);
    let mark = Rect::from_center_size(Pos2::new(line.left() + 22.0, cy), Vec2::splat(16.0));
    ui.painter().text(mark.center(), Align2::CENTER_CENTER, glyph, icon_font(13.0), color);
    ui.interact(mark, ui.scope_id().with(("assistant-card-status", card.id)), Sense::hover())
        .on_hover_text(status_label(card.status));

    let mut right = line.right() - 12.0;
    let buttons =
        Rect::from_min_max(Pos2::new(line.left(), cy - BUTTON_H / 2.0), Pos2::new(right, cy + BUTTON_H / 2.0));
    // Only where something was done: a refused, expired or undone card leads nowhere new.
    let done = matches!(card.status, CardStatus::Running | CardStatus::Done | CardStatus::Failed);
    if done
        && leads(&card.target)
        && button(
            app,
            ui,
            &mut right,
            buttons,
            (card.id, "move"),
            format!("{name}:move"),
            "이동",
            false,
            true,
            "이 카드의 자리로 가요",
            "",
        )
    {
        acts.push(Act::Go(card.target.clone()));
    }
    let busy = app.feat.assistant.strip.busy.get(&card.id) == Some(&Pending::Undo);
    if card.can_undo
        && button(
            app,
            ui,
            &mut right,
            buttons,
            (card.id, "undo"),
            format!("{name}:undo"),
            "취소",
            false,
            !busy,
            "한 일을 되돌려요",
            "보내는 중이에요",
        )
    {
        acts.push(Act::Undo(card.id));
    }
    let st = &mut app.feat.assistant.strip;
    let dim = matches!(card.status, CardStatus::Denied | CardStatus::Expired | CardStatus::Undone);
    let text = Rect::from_min_max(Pos2::new(line.left() + 36.0, line.top()), Pos2::new(right - 8.0, line.bottom()));
    let spoken = one_line(st, ui, &ctx, text, &card.summary, font(12.5), if dim { c::text_3() } else { c::text() });
    let label = format!("{}: {spoken}", status_label(card.status));
    ui.interact(text, ui.scope_id().with(("assistant-card-row", card.id)), Sense::hover())
        .widget_info(move || egui::WidgetInfo::labeled(egui::Role::ListItem, true, &label));
    if let Some(why) = why {
        let under = Rect::from_min_max(
            Pos2::new(text.left(), line.bottom() - 6.0),
            Pos2::new(rect.right() - 12.0, rect.bottom() - 2.0),
        );
        one_line(st, ui, &ctx, under, &why, font(11.5), c::text_3());
    }
}

/// Places the assistant found, each with [이동]; a session also with its CLI and what it does or
/// when it was last used, and [멈추기] while it runs.
fn list(app: &mut App, ui: &mut egui::Ui, name: &str, card: &Card, places: usize, acts: &mut Vec<Act>) {
    let ctx = ui.ctx().clone();
    let width = ui.available_width();
    let (head, _) = ui.allocate_exact_size(Vec2::new(width, ROW), Sense::hover());
    ui.painter().text(
        Pos2::new(head.left() + 22.0, head.center().y),
        Align2::CENTER_CENTER,
        icons::LIST,
        icon_font(13.0),
        c::text_2(),
    );
    let text =
        Rect::from_min_max(Pos2::new(head.left() + 36.0, head.top()), Pos2::new(head.right() - 12.0, head.bottom()));
    one_line(&mut app.feat.assistant.strip, ui, &ctx, text, &card.summary, font(12.5), c::text());
    for (i, item) in card.items.iter().take(places).enumerate() {
        let session = item.target.session_id.and_then(|id| known(app, id));
        let (rect, _) = ui.allocate_exact_size(Vec2::new(width, ITEM), Sense::hover());
        let cy = rect.center().y;
        let mut right = rect.right() - 12.0;
        let buttons =
            Rect::from_min_max(Pos2::new(rect.left(), cy - BUTTON_H / 2.0), Pos2::new(right, cy + BUTTON_H / 2.0));
        let key = (card.id, "move", i);
        if leads(&item.target)
            && button(
                app,
                ui,
                &mut right,
                buttons,
                key,
                format!("{name}:move:{i}"),
                "이동",
                false,
                true,
                "이 자리로 가요",
                "",
            )
        {
            acts.push(Act::Go(item.target.clone()));
        }
        if let Some((id, _, status)) = &session
            && status.alive
            && button(
                app,
                ui,
                &mut right,
                buttons,
                (card.id, "stop", i),
                format!("{name}:stop:{i}"),
                "멈추기",
                false,
                true,
                "이 세션의 실행을 멈춰요 (먼저 물어봐요)",
                "",
            )
        {
            acts.push(Act::Stop(*id));
        }
        if let Some((_, info, status)) = &session {
            let badge = Rect::from_center_size(Pos2::new(rect.left() + 22.0, cy), Vec2::splat(18.0));
            crate::theme::paint_tool_badge(ui.painter(), badge, info.session.tool, c::control());
            let state = if status.alive {
                status.label.clone()
            } else {
                data::ago(data::last_activity(&info.session, info.live.as_ref()))
            };
            let galley = ui.painter().layout_no_wrap(state, font(11.5), c::text_3());
            right -= galley.size().x + 4.0;
            ui.painter().galley(Pos2::new(right, cy - galley.size().y / 2.0), galley, c::text_3());
        }
        let text = Rect::from_min_max(Pos2::new(rect.left() + 36.0, rect.top()), Pos2::new(right - 8.0, rect.bottom()));
        one_line(&mut app.feat.assistant.strip, ui, &ctx, text, &item.label, font(12.0), c::text_2());
    }
}

fn foot(app: &mut App, ui: &mut egui::Ui, hidden: usize, expanded: bool, acts: &mut Vec<Act>) {
    let label = if expanded { "접기".to_string() } else { format!("모두 보기 · {hidden}개 더") };
    let tip = if expanded { "띠를 줄여요" } else { "모든 카드를 봐요" };
    if wide_button(app, ui, "assistant-cards-all", "assistant:cards:all".into(), &label, tip) {
        acts.push(if expanded { Act::Collapse } else { Act::Expand(None) });
    }
}

/// A line with only a button at its right end.
fn wide_button(
    app: &mut App,
    ui: &mut egui::Ui,
    key: impl std::hash::Hash + std::fmt::Debug,
    name: String,
    label: &str,
    tip: &str,
) -> bool {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), FOOT), Sense::hover());
    let mut right = rect.right() - 12.0;
    let area = Rect::from_center_size(rect.center(), Vec2::new(rect.width(), BUTTON_H));
    button(app, ui, &mut right, area, key, name, label, false, true, tip, "")
}

/// A small button at the right end of `area`, left of `right`, which moves left past it. Its
/// identity comes from `key` (the card and what it does), not from where it is: a press on one
/// card's button never becomes a click on the card that took its place.
#[allow(clippy::too_many_arguments)]
#[cfg_attr(not(test), allow(unused_variables))]
fn button(
    app: &mut App,
    ui: &mut egui::Ui,
    right: &mut f32,
    area: Rect,
    key: impl std::hash::Hash + std::fmt::Debug,
    name: String,
    label: &str,
    primary: bool,
    enabled: bool,
    tip: &str,
    disabled_tip: &str,
) -> bool {
    let (rect, galley) = place(ui, *right, area, label);
    *right = rect.left() - 6.0;
    let resp = ui.interact(
        rect,
        ui.scope_id().with(("assistant-card-button", key)),
        if enabled { Sense::click() } else { Sense::hover() },
    );
    let text = label.to_string();
    resp.widget_info(move || egui::WidgetInfo::labeled(egui::Role::Button, enabled, &text));
    let hot = enabled && (resp.hovered() || resp.has_focus());
    let (fill, fg) = match (primary, enabled) {
        (_, false) => (c::control(), c::text_off()),
        (true, true) => (if hot { c::ember().gamma_multiply(0.85) } else { c::ember() }, c::on_ember()),
        (false, true) => (if hot { c::control_hover() } else { c::control() }, c::text()),
    };
    ui.painter().rect_filled(rect, CornerRadius::same(5), fill);
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, fg);
    crate::theme::focus_ring(ui, &resp, CornerRadius::same(5));
    verify::target(&name, rect);
    #[cfg(test)]
    app.feat.assistant.strip.drawn.push(Drawn { name, rect, enabled });
    let resp =
        if enabled || disabled_tip.is_empty() { resp.on_hover_text(tip) } else { resp.on_hover_text(disabled_tip) };
    enabled && resp.clicked()
}

/// Where [`button`] draws a button with `label` at the right end of `area`, left of `right`, and
/// its label laid out.
fn place(ui: &egui::Ui, right: f32, area: Rect, label: &str) -> (Rect, Arc<egui::Galley>) {
    let galley = ui.painter().layout_no_wrap(label.to_string(), medium(11.5), c::text());
    let w = galley.size().x + 18.0;
    let rect = Rect::from_min_size(Pos2::new(right - w, area.center().y - BUTTON_H / 2.0), Vec2::new(w, BUTTON_H));
    (rect, galley)
}

/// `text` as the strip draws it.
fn text_job(
    st: &mut Strip,
    ctx: &egui::Context,
    s: &str,
    font: FontId,
    color: Color32,
    wrap: TextWrapping,
) -> egui::text::LayoutJob {
    text::job(&st.texts.pieces(ctx, s, &font), &font, color, wrap)
}

/// `s` in one line of `rect`, shortened with "…" when it does not fit; then the whole of it on
/// hover. Returns what is read out for it.
fn one_line(
    st: &mut Strip,
    ui: &egui::Ui,
    ctx: &egui::Context,
    rect: Rect,
    s: &str,
    font: FontId,
    color: Color32,
) -> String {
    let flat = s.replace(['\n', '\t'], " ");
    let job = text_job(st, ctx, &flat, font.clone(), color, TextWrapping::truncate_at_width(rect.width().max(0.0)));
    let spoken = job.text.clone();
    let galley = ui.painter().layout_job(job);
    let pos = Pos2::new(rect.left(), rect.center().y - galley.size().y / 2.0);
    let clip = rect.expand2(Vec2::new(0.0, 4.0)).intersect(ui.clip_rect());
    if clip.is_positive() {
        ui.painter().with_clip_rect(clip).galley(pos, galley.clone(), color);
    }
    if galley.elided {
        let whole = text_job(st, ctx, s, font, color, TextWrapping::wrap_at_width(420.0));
        ui.interact(
            rect,
            ui.scope_id().with(("assistant-card-text", rect.min.x as i32, rect.min.y as i32)),
            Sense::hover(),
        )
        .on_hover_text(whole);
    }
    spoken
}

/// The parts of `rect` (drawn on the window's layer `ours`), as ranges of y from top to bottom,
/// that no layer above `ours` covered in the last frame: toasts, menus, dialogs, tooltips, a
/// floating panel. A layer over any part of `rect` takes out the whole band of y it spans, across
/// the full width of `rect`. The bands are pixels, not lines of text: a line partly under a layer
/// keeps the part outside that band, and its covered part may be counted in another frame. A
/// layer is known here by its area; one drawn without an [`egui::Area`] must register its rect
/// (`Areas::set_state`) to count.
fn uncovered(ctx: &egui::Context, ours: LayerId, rect: Rect) -> Vec<(f32, f32)> {
    let covers: Vec<Rect> = ctx.memory(|m| {
        let order: Vec<LayerId> = m.layer_ids().collect();
        let mine = order.iter().position(|l| *l == ours);
        order
            .iter()
            .enumerate()
            // Back to front: above ours if after it; a layer without an area (a panel) is below
            // every area of its order.
            .filter(|(i, l)| match mine {
                Some(at) => *i > at,
                None => l.order >= ours.order,
            })
            .filter(|(_, l)| m.areas().is_visible(l))
            .filter_map(|(_, l)| m.area_rect(l.id))
            .collect()
    });
    let mut parts = vec![(rect.top(), rect.bottom())];
    for cover in covers.iter().filter(|r| r.is_positive() && r.intersects(rect)) {
        let (top, bottom) = (cover.top(), cover.bottom());
        parts =
            parts.into_iter().flat_map(|(a, b)| [(a, b.min(top)), (a.max(bottom), b)]).filter(|(a, b)| b > a).collect();
    }
    parts
}

/// A soft end over text that goes on below `rect`.
fn fade(ui: &egui::Ui, rect: Rect, ground: Color32) {
    let steps = 4;
    for i in 0..steps {
        let t = (i + 1) as f32 / steps as f32;
        let h = rect.height() / steps as f32;
        let band = Rect::from_min_size(Pos2::new(rect.left(), rect.top() + h * i as f32), Vec2::new(rect.width(), h));
        ui.painter().rect_filled(band, CornerRadius::ZERO, ground.gamma_multiply(t * 0.9));
    }
}

/// The card leads somewhere [`super::show::go`] can go.
fn leads(target: &CardTarget) -> bool {
    target.project_id.is_some() || target.workspace_id.is_some() || target.session_id.is_some()
}

/// A session of this computer and what it does now, once the window knows it.
fn known(app: &mut App, id: SessionId) -> Option<(SessionId, Arc<SessionInfo>, data::Status)> {
    let info = app.hub.query::<SessionsGet>(HostKey::Local, &ById { id }).data?;
    let status = data::status(&info.session, data::live_of(app, HostKey::Local, &info).as_ref());
    Some((id, info, status))
}

/// Why nothing, or not all, was done: the dimmed line under a card.
fn reason(card: &Card) -> Option<String> {
    match card.status {
        CardStatus::Failed => Some(card.error.clone().unwrap_or_else(|| "하지 못했어요".into())),
        CardStatus::Denied => Some("거절해서 하지 않았어요".into()),
        CardStatus::Expired => Some("답이 없어 하지 않았어요".into()),
        CardStatus::Undone => Some("취소했어요".into()),
        CardStatus::Waiting | CardStatus::Running | CardStatus::Done => None,
    }
}

fn status_label(status: CardStatus) -> &'static str {
    match status {
        CardStatus::Waiting => "확인 대기",
        CardStatus::Running => "진행 중",
        CardStatus::Done => "완료",
        CardStatus::Failed => "실패",
        CardStatus::Denied => "거절함",
        CardStatus::Expired => "답 없음",
        CardStatus::Undone => "취소함",
    }
}

fn status_mark(status: CardStatus) -> (&'static str, Color32) {
    match status {
        CardStatus::Waiting => (icons::CIRCLE_ALERT, c::ember()),
        CardStatus::Running => (icons::LOADER_CIRCLE, c::sky()),
        CardStatus::Done => (icons::CHECK, c::mint()),
        CardStatus::Failed => (icons::CIRCLE_X, c::rose()),
        CardStatus::Denied => (icons::BAN, c::text_3()),
        CardStatus::Expired => (icons::TIMER_OFF, c::text_3()),
        CardStatus::Undone => (icons::UNDO_2, c::text_3()),
    }
}

fn kind_label(kind: CardKind) -> &'static str {
    match kind {
        CardKind::ProjectAdd => "프로젝트 등록",
        CardKind::ProjectUpdate => "프로젝트 바꾸기",
        CardKind::ProjectArchive => "프로젝트 보관",
        CardKind::WorktreeNew => "작업 공간 만들기",
        CardKind::WorktreeRemove => "작업 공간 지우기",
        CardKind::SessionStart => "세션 시작",
        CardKind::SessionRename => "세션 이름 바꾸기",
        CardKind::SessionStop => "실행 멈추기",
        CardKind::SessionArchive => "세션 보관",
        CardKind::Delegate => "일 맡기기",
        CardKind::Send => "입력 보내기",
        CardKind::NoteAdd => "노트 쓰기",
        CardKind::NoteAppend => "노트에 덧붙이기",
        CardKind::NoteDelete => "노트 지우기",
        CardKind::Results => "찾은 곳",
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::client::HostKey;
    use crate::views::assistant::card_area;
    use egui::{Pos2, Vec2};
    use runwick_core::api::assistant::{CardItem, CardKind, CardStatus, CardTarget};
    use runwick_core::api::projects::ById;
    use runwick_core::api::sessions::{Phase, SessionLive, SessionsGet, Tool};
    use uuid::Uuid;

    /// The assistant tab under its head, at the default width.
    const AREA: Rect = Rect { min: Pos2::new(0.0, 84.0), max: Pos2::new(560.0, 744.0) };

    pub(crate) fn card(kind: CardKind, status: CardStatus, summary: &str) -> Card {
        Card {
            id: Uuid::now_v7(),
            assistant_id: Uuid::nil(),
            kind,
            status,
            summary: summary.into(),
            detail: None,
            error: None,
            target: CardTarget::default(),
            created_at: runwick_core::now(),
            decided_at: None,
            can_undo: false,
            items: Vec::new(),
        }
    }

    fn session_target() -> CardTarget {
        CardTarget {
            project_id: Some(Uuid::new_v4()),
            workspace_id: Some(Uuid::new_v4()),
            session_id: Some(Uuid::new_v4()),
            note_id: None,
        }
    }

    /// A tab showing `cards`: the strip `card_area` gives them in `area`, drawn frame by frame
    /// with the window's toasts over it.
    struct Tab {
        ctx: egui::Context,
        app: App,
        cards: Vec<Card>,
        time: f64,
        area: Rect,
    }

    impl Tab {
        fn new(cards: Vec<Card>) -> Self {
            let ctx = egui::Context::default();
            let app = App::offline(&ctx);
            Self { ctx, app, cards, time: 0.0, area: AREA }
        }

        fn areas(&self) -> (Rect, Rect) {
            card_area(self.area, strip_height(&self.cards, expanded(&self.app)))
        }

        fn frame_with(&mut self, events: Vec<egui::Event>) -> egui::FullOutput {
            self.time += 0.1;
            let (_, strip) = self.areas();
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(560.0, 744.0))),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let (app, cards) = (&mut self.app, &self.cards);
            let mut output = self.ctx.run_ui(input, |ui| {
                begin(app, cards, None);
                show(app, ui, strip, cards, None);
                crate::shell::toasts::show(app, ui.ctx());
            });
            output.textures_delta.clear();
            output
        }

        /// Frames in which the tab is not shown (closed, or another tab in its place).
        fn away(&mut self, frames: usize) {
            for _ in 0..frames {
                self.time += 0.1;
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(560.0, 744.0))),
                    time: Some(self.time),
                    ..Default::default()
                };
                let mut output = self.ctx.run_ui(input, |_| {});
                output.textures_delta.clear();
            }
        }

        fn frame(&mut self) -> egui::FullOutput {
            self.frame_with(Vec::new())
        }

        /// Frames until `seconds` passed.
        fn wait(&mut self, seconds: f64) {
            let until = self.time + seconds;
            while self.time < until {
                self.frame();
            }
        }

        fn button(&self, name: &str) -> Option<Drawn> {
            self.app.feat.assistant.strip.drawn.iter().find(|d| d.name == name).cloned()
        }

        fn names(&self) -> Vec<String> {
            self.app.feat.assistant.strip.drawn.iter().map(|d| d.name.clone()).collect()
        }

        fn click(&mut self, name: &str) {
            let at = self.button(name).unwrap_or_else(|| panic!("{name} is drawn: {:?}", self.names())).rect.center();
            let press = |pressed| egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            self.frame_with(vec![egui::Event::PointerMoved(at), press(true)]);
            self.frame_with(vec![press(false)]);
            self.frame();
        }

        fn scroll_down(&mut self, frames: usize) {
            let at = self.areas().1.center();
            for _ in 0..frames {
                self.frame_with(vec![
                    egui::Event::PointerMoved(at),
                    egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: Vec2::new(0.0, -120.0),
                        phase: egui::TouchPhase::Move,
                        source: egui::MouseWheelSource::Unknown,
                        modifiers: egui::Modifiers::NONE,
                    },
                ]);
            }
        }

        /// Requests the window sent to the host since the last call (offline, each one fails).
        fn sent(&mut self) -> usize {
            let tasks = self.app.hub.pump().1;
            let n = tasks.len();
            for task in tasks {
                task(&mut self.app);
            }
            n
        }
    }

    fn texts(output: &egui::FullOutput) -> Vec<(String, Rect, Rect)> {
        fn walk(shape: &egui::Shape, clip: Rect, out: &mut Vec<(String, Rect, Rect)>) {
            match shape {
                egui::Shape::Text(t) => out.push((t.galley.text().to_string(), t.visual_bounding_rect(), clip)),
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, clip, out)),
                _ => {}
            }
        }
        let mut out = Vec::new();
        output.shapes.iter().for_each(|s| walk(&s.shape, s.clip_rect, &mut out));
        out
    }

    fn shows(output: &egui::FullOutput, text: &str) -> bool {
        texts(output).iter().any(|(t, rect, clip)| t.contains(text) && clip.intersects(*rect))
    }

    #[test]
    fn a_waiting_card_offers_allow_and_deny_inside_the_strip() {
        let ask = card(CardKind::SessionStop, CardStatus::Waiting, "‘빌드’ 세션의 실행을 멈춰요");
        let mut tab = Tab::new(vec![ask.clone()]);
        let (terminal, strip) = tab.areas();
        assert!(strip.height() > 0.0 && terminal.bottom() <= strip.top());
        let output = tab.frame();
        assert!(shows(&output, "‘빌드’ 세션의 실행을 멈춰요"), "the whole request is shown");
        for name in ["assistant:card:0:allow", "assistant:card:0:deny"] {
            let b = tab.button(name).unwrap_or_else(|| panic!("{name}: {:?}", tab.names()));
            assert!(strip.contains_rect(b.rect) && !terminal.intersects(b.rect), "{name} is in the strip");
        }
        assert!(tab.button("assistant:card:0:move").is_none() && tab.button("assistant:card:0:undo").is_none());
        assert!(
            !tab.button("assistant:card:0:allow").unwrap().enabled,
            "a card that just appeared is not allowed by a click meant for something else"
        );
        tab.wait(1.0);
        assert!(tab.button("assistant:card:0:allow").unwrap().enabled, "a short request can be allowed once seen");
        assert!(tab.button("assistant:card:0:deny").unwrap().enabled);

        tab.click("assistant:card:0:deny");
        assert_eq!(tab.sent(), 1, "the answer goes to the host");
        assert_eq!(tab.app.toasts.len(), 1, "and when the host cannot be reached, the window says so");

        // Answered elsewhere: no buttons to answer it again.
        for status in [CardStatus::Denied, CardStatus::Expired, CardStatus::Running, CardStatus::Done] {
            tab.cards = vec![Card { status, ..ask.clone() }];
            let output = tab.frame();
            assert!(tab.button("assistant:card:0:allow").is_none(), "{status:?}");
            assert!(tab.button("assistant:card:0:deny").is_none(), "{status:?}");
            assert!(shows(&output, "멈춰요"), "{status:?}: the card stays");
        }
    }

    #[test]
    fn a_done_start_offers_move_and_undo() {
        let started = Card {
            target: session_target(),
            can_undo: true,
            ..card(CardKind::SessionStart, CardStatus::Done, "‘빌드’에 Claude Code 세션을 시작했어요")
        };
        let renamed = card(CardKind::SessionRename, CardStatus::Done, "세션 이름을 ‘정리’로 바꿨어요");
        let failed = Card {
            target: CardTarget { workspace_id: Some(Uuid::new_v4()), ..Default::default() },
            error: Some("git worktree add가 실패했어요".into()),
            ..card(CardKind::WorktreeNew, CardStatus::Failed, "작업 공간 ‘feature’를 만들었어요")
        };
        let mut tab = Tab::new(vec![started.clone(), renamed, failed]);
        let output = tab.frame();
        let names = tab.names();
        assert!(names.contains(&"assistant:card:0:move".into()) && names.contains(&"assistant:card:0:undo".into()));
        assert!(!names.iter().any(|n| n.starts_with("assistant:card:1:")), "no place and nothing to undo: {names:?}");
        assert!(names.contains(&"assistant:card:2:move".into()), "a failed action that made a place leads there");
        assert!(!names.contains(&"assistant:card:2:undo".into()));
        assert!(shows(&output, "git worktree add가 실패했어요"), "a failure says why");
        assert!(!names.iter().any(|n| n.ends_with(":allow") || n.ends_with(":deny")));

        tab.click("assistant:card:0:move");
        assert_eq!(
            tab.app.feat.assistant.show_waiting.as_ref(),
            Some(&started.target),
            "[이동] goes where the card leads (waiting here for the session to load)"
        );
        assert_eq!(tab.sent(), 0, "going somewhere asks nothing of the host");
        tab.click("assistant:card:0:undo");
        assert_eq!(tab.sent(), 1, "the host decides whether it can still be undone");

        // Undone, or too old to undo: no [취소].
        tab.cards = vec![Card { status: CardStatus::Undone, can_undo: false, ..started.clone() }];
        tab.frame();
        assert!(tab.button("assistant:card:0:undo").is_none());
    }

    #[test]
    fn the_strip_never_covers_the_terminal() {
        assert_eq!(strip_height(&[], false), 0.0);
        assert_eq!(strip_height(&[], true), 0.0);
        assert_eq!(card_area(AREA, strip_height(&[], false)).0, AREA, "without cards the terminal has it all");

        let mut cards = vec![Card {
            detail: Some("한 줄\n".repeat(80)),
            ..card(CardKind::Send, CardStatus::Waiting, "‘빌드’ 세션에 입력을 보내요")
        }];
        cards.extend((0..12).map(|i| card(CardKind::NoteAdd, CardStatus::Done, &format!("노트 {i}을 썼어요"))));
        cards.push(Card {
            items: (0..20).map(|i| CardItem { label: format!("세션 {i}"), target: session_target() }).collect(),
            ..card(CardKind::Results, CardStatus::Done, "세션 20개를 찾았어요")
        });
        let mut tab = Tab::new(cards);
        for expand in [false, true] {
            tab.app.feat.assistant.strip.expanded = expand;
            let (terminal, strip) = tab.areas();
            assert!(terminal.bottom() <= strip.top(), "expanded {expand}");
            assert!(strip.height() <= AREA.height() / 2.0 + 0.5, "expanded {expand}: at most half");
            let output = tab.frame();
            for shape in &output.shapes {
                assert!(
                    strip.contains_rect(shape.clip_rect),
                    "expanded {expand}: something is drawn over the terminal: {:?} {:?}",
                    shape.clip_rect,
                    shape.shape.visual_bounding_rect()
                );
            }
            for d in &tab.app.feat.assistant.strip.drawn {
                assert!(!d.rect.intersects(terminal) || !strip.intersects(d.rect), "{}", d.name);
            }
        }
        tab.app.feat.assistant.strip.expanded = false;
        let collapsed = tab.areas().1.height();
        tab.app.feat.assistant.strip.expanded = true;
        assert!(tab.areas().1.height() > collapsed, "모두 보기 gives the strip more room");
        let only_done = [card(CardKind::NoteAdd, CardStatus::Done, "노트를 썼어요")];
        assert!(strip_height(&only_done, false) > 0.0 && strip_height(&only_done, false) < 80.0);
    }

    #[test]
    fn a_long_request_expands_before_it_can_be_allowed() {
        let detail: String = (1..=10).map(|i| format!("{i}번째 줄: cargo test --workspace\n")).collect();
        let ask = Card {
            detail: Some(detail),
            ..card(CardKind::Send, CardStatus::Waiting, "‘빌드’ 세션에 입력을 보내요")
        };
        let mut tab = Tab::new(vec![ask]);
        tab.frame();
        tab.wait(1.0);
        assert!(!tab.button("assistant:card:0:allow").unwrap().enabled, "the end of the text is not shown yet");
        assert!(tab.button("assistant:card:0:deny").unwrap().enabled, "refusing needs no reading");
        tab.click("assistant:card:0:expand");
        assert!(expanded(&tab.app));
        tab.wait(1.0);
        let output = tab.frame();
        assert!(shows(&output, "10번째 줄"), "expanded, the whole text is there");
        assert!(tab.button("assistant:card:0:allow").unwrap().enabled, "all of it was shown");
    }

    #[test]
    fn a_detail_longer_than_the_strip_cannot_be_allowed_until_scrolled_to_its_end() {
        let detail: String = (1..=120).map(|i| format!("{i}번째 줄\n")).collect::<String>() + "마지막 줄";
        let ask = Card {
            detail: Some(detail),
            ..card(CardKind::NoteDelete, CardStatus::Waiting, "노트 ‘회의’를 지워요")
        };
        let mut tab = Tab::new(vec![ask]);
        tab.frame();
        tab.click("assistant:card:0:expand");
        tab.wait(1.0);
        assert!(!tab.button("assistant:card:0:allow").unwrap().enabled, "expanded, but the end is still below");
        tab.scroll_down(60);
        let output = tab.frame();
        assert!(shows(&output, "마지막 줄"), "scrolled to the end");
        tab.wait(1.0);
        assert!(tab.button("assistant:card:0:allow").unwrap().enabled, "read to its end, it can be allowed");
    }

    pub(crate) fn running(info: &mut SessionInfo) {
        info.live = Some(SessionLive {
            last_run: None,
            exit_record_pending: false,
            run: None,
            id: info.session.id,
            phase: Phase::Running,
            busy: false,
            attention: None,
            last_output_at: None,
            cols: 80,
            rows: 24,
            pid: Some(1),
            input_owner: None,
            unread: false,
            error: None,
            error_kind: None,
            retry_resume: None,
            input_owner_client: None,
            foreground_job: false,
            input_prompt: true,
            leftovers: Vec::new(),
        });
    }

    #[test]
    fn a_results_card_lists_places_to_go() {
        use crate::views::assistant::tests::conversation;
        let mut busy = conversation(Tool::Claude, 3, None);
        running(&mut busy);
        let ended = conversation(Tool::Codex, 30, None);
        let at = |s: &SessionInfo| CardTarget { session_id: Some(s.session.id), ..Default::default() };
        let space = CardTarget { workspace_id: Some(Uuid::new_v4()), ..Default::default() };
        let found = Card {
            items: vec![
                CardItem { label: "빌드 세션".into(), target: at(&busy) },
                CardItem { label: "테스트 세션".into(), target: at(&ended) },
                CardItem { label: "feature 공간".into(), target: space.clone() },
            ],
            ..card(CardKind::Results, CardStatus::Done, "3곳을 찾았어요")
        };
        let older = Card {
            items: vec![CardItem { label: "옛 결과".into(), target: at(&ended) }],
            ..card(CardKind::Results, CardStatus::Done, "1곳을 찾았어요")
        };
        let mut tab = Tab::new(vec![found, older]);
        for info in [&busy, &ended] {
            tab.app.hub.seed::<SessionsGet>(HostKey::Local, &ById { id: info.session.id }, info.clone());
        }
        let output = tab.frame();
        assert!(shows(&output, "빌드 세션") && shows(&output, "feature 공간"));
        assert!(!shows(&output, "옛 결과"), "only the newest list of places is shown");
        let names = tab.names();
        for i in 0..3 {
            assert!(names.contains(&format!("assistant:card:0:move:{i}")), "{i}: {names:?}");
        }
        assert!(names.contains(&"assistant:card:0:stop:0".into()), "a running session can be stopped");
        assert!(!names.iter().any(|n| n.starts_with("assistant:card:0:stop:") && !n.ends_with(":0")), "{names:?}");

        tab.click("assistant:card:0:stop:0");
        let ask = tab.app.shell.modal.stop.as_ref().expect("the window's own stop confirmation opens");
        assert_eq!((ask.host, ask.session), (HostKey::Local, busy.session.id));
        assert_eq!(tab.sent(), 0, "nothing is stopped, and no card asks, before the person confirms");

        tab.click("assistant:card:0:move:2");
        assert_eq!(tab.app.feat.assistant.show_waiting, Some(space), "[이동] goes to the place");
    }

    #[test]
    fn a_card_answered_elsewhere_refreshes_and_says_so() {
        use runwick_core::rpc::{RpcError, codes};
        let ctx = egui::Context::default();
        let mut app = App::offline(&ctx);
        let id = Uuid::new_v4();
        app.hub.seed::<runwick_core::api::assistant::AssistantCards>(HostKey::Local, &ById { id }, Vec::new());
        answered(&mut app, Uuid::nil(), Err(RpcError::new(codes::CONFLICT, "이미 답했거나 시간이 지난 카드예요")));
        assert_eq!(app.toasts.len(), 1);
        assert_eq!(app.toasts[0].text, "이미 답했거나 시간이 지난 카드예요", "the host's own words");
        assert!(
            app.hub.is_stale::<runwick_core::api::assistant::AssistantCards>(HostKey::Local, &ById { id }),
            "the cards are read again"
        );
    }

    #[test]
    fn a_double_click_on_allow_sends_once() {
        let mut tab = Tab::new(vec![card(CardKind::SessionStop, CardStatus::Waiting, "‘빌드’ 세션의 실행을 멈춰요")]);
        tab.wait(1.0);
        tab.click("assistant:card:0:allow");
        tab.click("assistant:card:0:allow");
        assert_eq!(tab.sent(), 1, "the second click finds the answer on its way");
    }

    #[test]
    fn undo_works_once_an_allowed_card_is_done() {
        let ask = card(CardKind::SessionStart, CardStatus::Waiting, "‘빌드’에 새 세션을 시작해요");
        let mut tab = Tab::new(vec![ask.clone()]);
        tab.wait(1.0);
        tab.click("assistant:card:0:allow");
        // The answer is still on its way (or came back unseen); the host already lists the card
        // as done and undoable.
        tab.cards = vec![Card { status: CardStatus::Done, can_undo: true, target: session_target(), ..ask }];
        tab.frame();
        assert!(tab.button("assistant:card:0:undo").expect("undoable").enabled, "[취소] works");
        tab.click("assistant:card:0:undo");
        assert_eq!(tab.sent(), 2, "the answer and the undo");
    }

    #[test]
    fn allow_waits_again_when_the_card_comes_back_or_moves() {
        let mut tab = Tab::new(vec![card(CardKind::SessionStop, CardStatus::Waiting, "‘빌드’ 세션의 실행을 멈춰요")]);
        tab.wait(1.0);
        assert!(tab.button("assistant:card:0:allow").unwrap().enabled);
        tab.away(3);
        tab.frame();
        assert!(!tab.button("assistant:card:0:allow").unwrap().enabled, "back on screen, it waits again");
        tab.wait(1.0);
        assert!(tab.button("assistant:card:0:allow").unwrap().enabled);
        tab.area = Rect::from_min_max(AREA.min + Vec2::new(120.0, 0.0), AREA.max);
        tab.frame();
        assert!(!tab.button("assistant:card:0:allow").unwrap().enabled, "the strip changed under the pointer");
        tab.wait(1.0);
        assert!(tab.button("assistant:card:0:allow").unwrap().enabled);
    }

    /// The rects of the layers drawn as toasts (and tooltips) in the last frame.
    fn tooltip_layers(tab: &Tab) -> Vec<Rect> {
        tab.ctx.memory(|m| {
            m.layer_ids()
                .filter(|l| l.order == egui::Order::Tooltip && m.areas().is_visible(l))
                .filter_map(|l| m.area_rect(l.id))
                .collect()
        })
    }

    /// A layer over [허용] takes the clicks meant for it: the click that closes a toast, the second
    /// click of a double-click, a click as a toast expires. The assistant can raise toasts, so
    /// once the layer goes [허용] waits again for the whole settle time.
    #[test]
    fn allow_waits_again_after_a_toast_over_it_goes() {
        let mut tab = Tab::new(vec![card(CardKind::SessionStop, CardStatus::Waiting, "‘빌드’ 세션의 실행을 멈춰요")]);
        tab.wait(1.0);
        assert!(tab.button("assistant:card:0:allow").unwrap().enabled, "read and still: it can be allowed");
        for i in 0..4 {
            tab.app.toast_error(&format!("‘없는 곳 {i}’을 찾지 못했어요"));
        }
        tab.wait(1.0);
        let allow = tab.button("assistant:card:0:allow").unwrap();
        let toasts = tooltip_layers(&tab);
        assert!(
            toasts.iter().any(|r| r.intersects(allow.rect)),
            "the toasts cover [허용]: {toasts:?} {:?}",
            allow.rect
        );
        assert!(!allow.enabled, "under the toasts");

        tab.app.toasts.clear();
        tab.frame();
        assert!(!tab.button("assistant:card:0:allow").unwrap().enabled, "the first frame without the toasts");
        tab.click("assistant:card:0:allow");
        assert_eq!(tab.sent(), 0, "a click right after the toasts went allows nothing");
        tab.wait(0.2);
        assert!(!tab.button("assistant:card:0:allow").unwrap().enabled, "it waits the whole settle time");
        tab.wait(1.0);
        assert!(tab.button("assistant:card:0:allow").unwrap().enabled, "and then it can be allowed");
        tab.click("assistant:card:0:allow");
        assert_eq!(tab.sent(), 1);
    }

    /// [허용]'s own tooltip is no layer over it: the pointer may rest on the button while it waits.
    /// (A long text, expanded; a short one is the next test.)
    #[test]
    fn allow_works_with_the_pointer_resting_on_it() {
        let detail: String = (1..=10).map(|i| format!("{i}번째 줄: cargo test --workspace\n")).collect();
        let ask = Card {
            detail: Some(detail),
            ..card(CardKind::Send, CardStatus::Waiting, "‘빌드’ 세션에 입력을 보내요")
        };
        let mut tab = Tab::new(vec![ask]);
        tab.frame();
        tab.click("assistant:card:0:expand");
        tab.frame();
        let at = tab.button("assistant:card:0:allow").unwrap().rect.center();
        tab.frame_with(vec![egui::Event::PointerMoved(at)]);
        tab.wait(2.0);
        assert!(!tooltip_layers(&tab).is_empty(), "the tooltip shows");
        assert!(tab.button("assistant:card:0:allow").unwrap().enabled);
    }

    /// A short text leaves the lower part of its collapsed box empty. [허용]'s tooltip over the
    /// band of the text leaves only that empty part on screen, which holds none of the text: it
    /// must not count as a part seen apart from the rest, which would keep [허용] off for good.
    #[test]
    fn allow_works_with_its_tooltip_over_a_short_text() {
        let mut tab = Tab::new(vec![card(CardKind::SessionStop, CardStatus::Waiting, "‘빌드’ 세션의 실행을 멈춰요")]);
        tab.frame();
        let at = tab.button("assistant:card:0:allow").unwrap().rect.center();
        tab.frame_with(vec![egui::Event::PointerMoved(at)]);
        tab.wait(2.0);
        // Over the box, in the band of the text's line (a layer takes out the whole band).
        let summary = texts(&tab.frame()).into_iter().find(|(t, ..)| t.contains("‘빌드’")).unwrap().1;
        let line = Rect::from_x_y_ranges(tab.areas().1.x_range(), summary.y_range());
        let tips = tooltip_layers(&tab);
        assert!(
            tips.iter().any(|r| r.intersects(line) && r.top() <= line.top() && r.bottom() >= line.bottom()),
            "the tooltip hides the text: {tips:?} {line:?}"
        );
        assert!(tab.button("assistant:card:0:allow").unwrap().enabled, "read before the tooltip came");

        tab.frame_with(vec![egui::Event::PointerGone]);
        tab.wait(3.0);
        assert!(tooltip_layers(&tab).is_empty(), "the tooltip went");
        assert!(tab.button("assistant:card:0:allow").unwrap().enabled, "and after it went");
        tab.click("assistant:card:0:allow");
        assert_eq!(tab.sent(), 1);
    }

    /// A range with no text in it (above the text, below its end, or empty) is no part of it seen:
    /// it neither stands apart for good, so that the text never counts as read, nor bridges a part
    /// not seen.
    #[test]
    fn a_range_without_text_counts_for_nothing() {
        for outside in [(29.0, 68.0), (16.0, 16.0), (-20.0, -5.0), (-5.0, 0.0), (9.0, 4.0)] {
            let mut seen = Seen::default();
            seen.add(16.0, outside.0, outside.1);
            assert!(!seen.all(16.0), "{outside:?} alone");
            seen.add(16.0, 0.0, 16.0);
            assert!(seen.all(16.0), "{outside:?} then the text");
            let mut seen = Seen::default();
            seen.add(16.0, 0.0, 16.0);
            seen.add(16.0, outside.0, outside.1);
            assert!(seen.all(16.0), "the text then {outside:?}");
        }

        let mut seen = Seen::default();
        seen.add(16.0, 0.0, 7.0);
        seen.add(16.0, 12.0, 16.0);
        for i in 0..=10 {
            let y = 7.0 + 0.5 * i as f32;
            seen.add(16.0, y, y);
            seen.add(16.0, y + 0.4, y);
        }
        assert!(!seen.all(16.0), "7 to 12 was never on screen");

        assert!(Seen::default().has(16.0, 29.0, 68.0), "nothing of the text is there to see");
        assert!(!Seen::default().has(16.0, 10.0, 68.0));
    }

    #[test]
    fn text_under_a_toast_is_not_read() {
        let detail: String = (1..=120).map(|i| format!("{i}번째 줄\n")).collect::<String>() + "마지막 줄";
        let ask = Card {
            detail: Some(detail),
            ..card(CardKind::NoteDelete, CardStatus::Waiting, "노트 ‘회의’를 지워요")
        };
        let mut tab = Tab::new(vec![ask]);
        tab.frame();
        tab.click("assistant:card:0:expand");
        tab.app.toast_info("‘없는 곳’을 찾지 못했어요");
        tab.app.toast_info("‘다른 곳’을 찾지 못했어요");
        tab.wait(0.5);
        tab.scroll_down(60);
        tab.wait(1.0);
        assert!(!tab.button("assistant:card:0:allow").unwrap().enabled, "the last lines are under the toasts");
        tab.app.toasts.clear();
        tab.wait(1.0);
        assert!(tab.button("assistant:card:0:allow").unwrap().enabled, "shown once the toasts are gone");
    }
}
