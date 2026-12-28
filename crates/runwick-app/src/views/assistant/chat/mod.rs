//! The chat of the assistant's tab and of a session's pane (docs/assistant-chat.md): the conversation, what the CLI asks,
//! and the box to write in. The host runs the CLI and turns what it does into items; the window
//! reads them once (`chat.get`) and follows their changes ([`EVENT_CHAT`]).
//!
//! Verification names: `assistant:mode:{chat,terminal}`, `assistant:chat:{send,stop,latest}`,
//! `assistant:ask:{allow,always,deny}` and `assistant:choice:{<question>:<choice>,send,skip}`.

mod choose;
mod composer;
pub mod images;
mod past;
mod rows;

use crate::App;
use crate::client::{EVENT_CONN_LOST, EVENT_CONN_READY, HostKey};
use crate::theme::{self, c, font, ty};
use crate::views::assistant::cards::{self, Asked};
use egui::{Pos2, Rect, RichText, UiBuilder, Vec2};
use runwick_core::api::assistant::{Card, CardStatus};
use runwick_core::api::chat::*;
use runwick_core::api::sessions::{Session, SessionId, SessionInfo, SessionsView, Tool, View};
use runwick_core::rpc::{RpcError, codes};
use serde_json::Value;
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// After a failed read, the next one waits this long.
const RETRY: Duration = Duration::from_secs(3);

/// Where a chat is drawn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Place {
    #[default]
    Assistant,
    /// The pane of a session of a project.
    Session,
}

/// What the tab shows of a conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Face {
    /// It is not known yet how the conversation runs.
    Waiting,
    Chat,
    /// The CLI's own screen.
    Terminal,
    /// What is saved, as for any session: a record of another computer, or a host from before
    /// there was a chat.
    Saved,
}

#[derive(Default)]
pub struct State {
    chats: HashMap<SessionId, Chat>,
    /// This computer's host does not know the chat.
    old_host: bool,
}

/// What the window keeps of a conversation while it is open.
#[derive(Default)]
struct Chat {
    view: Option<ChatView>,
    reading: bool,
    /// What is known may be old: read it again.
    stale: bool,
    /// Changes that came while the view was being read.
    missed: Vec<Delta>,
    failed: Option<(String, Instant)>,
    /// What the person writes.
    draft: String,
    /// Something else than typing changed it: go on writing at its end.
    at_end: bool,
    /// The pictures that go with it.
    images: Vec<images::Attached>,
    /// Pastes and drops that are being read.
    preparing: usize,
    sending: Option<Sending>,
    changing: bool,
    /// The keyboard is for the box to write in: the person did not go elsewhere.
    typing: bool,
    /// The box had the keyboard when it was last drawn, in the frame `drawn`.
    focused: bool,
    drawn: Option<u64>,
    /// Give the box the keyboard when it is next drawn.
    wants_focus: bool,
    /// It was drawn before.
    known: bool,
    place: Place,
    /// Of a session's pane: how far its question was read, and so on. The assistant's is kept with
    /// its cards; one state for two chats on screen would be cleared by each for the other.
    strip: cards::Strip,
    /// Go to the end of the conversation.
    to_end: bool,
    past: past::Past,
    rows: rows::Memory,
    choose: choose::State,
}

/// A message on its way. It is shown until the conversation has it.
struct Sending {
    text: String,
    images: Vec<images::Attached>,
    epoch: uuid::Uuid,
    /// The newest item before it.
    after: u64,
    /// The host took it.
    taken: bool,
}

impl Chat {
    /// The view was read.
    fn read(&mut self, res: Result<ChatView, RpcError>) {
        self.reading = false;
        let missed = std::mem::take(&mut self.missed);
        match res {
            Err(e) => self.failed = Some((e.message, Instant::now())),
            Ok(view) => {
                self.failed = None;
                self.show(view);
                missed.iter().for_each(|delta| self.follow(delta));
                if self.sending.as_ref().is_some_and(|s| s.taken) {
                    self.sending = None;
                }
            }
        }
    }

    fn show(&mut self, view: ChatView) {
        let newer = |known: &ChatView| known.epoch == view.epoch && known.rev > view.rev;
        if !self.view.as_ref().is_some_and(newer) {
            self.view = Some(view);
        }
        self.arrived();
    }

    fn follow(&mut self, delta: &Delta) {
        if self.reading {
            self.missed.push(delta.clone());
        }
        let Some(view) = &mut self.view else { return };
        // What does not continue the view while it is read comes again after it.
        self.stale |= !view.apply(delta) && !self.reading;
        self.arrived();
    }

    /// Forget the message on its way once the conversation has it.
    fn arrived(&mut self) {
        let (Some(view), Some(s)) = (&self.view, &self.sending) else { return };
        let after = if view.epoch == s.epoch { s.after } else { 0 };
        let has = |i: &ChatItem| matches!(&i.body, Body::Sent { text, by_runwick: false, .. } if *text == s.text);
        if view.items.iter().rev().take_while(|i| i.id > after).any(has) {
            self.sending = None;
        }
    }

    fn turn(&self) -> Turn {
        self.view.as_ref().map_or(Turn::Idle, |v| v.turn)
    }

    /// The question that waits for the person, the oldest first.
    fn asks(&self) -> Option<&Ask> {
        self.view.iter().flat_map(|v| &v.items).find_map(|i| match &i.body {
            Body::Ask(ask) if ask.end.is_none() => Some(ask),
            _ => None,
        })
    }

    fn can_send(&self) -> bool {
        self.has_message()
            && self.preparing == 0
            && self.sending.is_none()
            && !self.changing
            && self.turn() == Turn::Idle
    }

    fn has_message(&self) -> bool {
        !self.draft.trim().is_empty() || !self.images.is_empty()
    }
}

pub fn on_event(app: &mut App, host: HostKey, topic: &str, data: &Value) {
    if host != HostKey::Local {
        return;
    }
    let st = &mut app.feat.assistant.chat;
    match topic {
        EVENT_CHAT => {
            let Ok(event) = serde_json::from_value::<ChatEvent>(data.clone()) else { return };
            let Some(chat) = st.chats.get_mut(&event.session_id) else { return };
            match &event.delta {
                Some(delta) => chat.follow(delta),
                None => chat.stale = true,
            }
        }
        EVENT_CONN_READY | EVENT_CONN_LOST => {
            st.old_host = false;
            for chat in st.chats.values_mut() {
                chat.stale = true;
                chat.failed = None;
            }
        }
        _ => {}
    }
}

/// How the tab shows `conv`; reads its chat when that is not known or old.
pub fn face(app: &mut App, conv: &SessionInfo) -> Face {
    let s = &conv.session;
    if s.origin_device.is_some() || !s.tool.is_agent() || app.feat.assistant.chat.old_host {
        return Face::Saved;
    }
    let chat = app.feat.assistant.chat.chats.entry(s.id).or_default();
    let wait = chat.failed.as_ref().map(|(_, at)| RETRY.saturating_sub(at.elapsed())).unwrap_or_default();
    if (chat.view.is_none() || chat.stale) && !chat.reading && wait.is_zero() {
        read(app, s.id);
    }
    match app.feat.assistant.chat.chats.get(&s.id).and_then(|c| c.view.as_ref()).map(|v| v.mode) {
        None => Face::Waiting,
        Some(Mode::Chat) => Face::Chat,
        Some(Mode::Terminal) => Face::Terminal,
    }
}

/// Whether the pane of a session offers the chat, by the same rule as the host.
pub fn eligible(host: HostKey, s: &Session) -> bool {
    host == HostKey::Local && s.tool.is_agent() && s.parent_id.is_none() && s.origin_device.is_none()
}

/// Whether a session the person starts now runs as a chat: when the dialogue is the usual view.
pub fn for_new(app: &App, host: HostKey, tool: Tool) -> bool {
    app.ui.conversation_default && host == HostKey::Local && tool.is_agent()
}

/// Whether the session runs as a chat right now.
pub fn runs(app: &App, host: HostKey, session: SessionId) -> bool {
    let view = app.feat.assistant.chat.chats.get(&session).and_then(|c| c.view.as_ref());
    host == HostKey::Local && view.is_some_and(|v| v.running && v.mode == Mode::Chat)
}

/// Whether the pane of a session has the box of a chat in place of a terminal.
pub fn in_pane(app: &App, host: HostKey, session: SessionId) -> bool {
    let view = app.feat.assistant.chat.chats.get(&session).and_then(|c| c.view.as_ref());
    host == HostKey::Local
        && app.ui.shows_conversation((host, session))
        && view.is_some_and(|v| v.mode == Mode::Chat || !v.running)
}

impl Chat {
    /// It is drawn in the frame `now`, or was in the one before.
    fn on_screen(&self, now: u64) -> bool {
        self.drawn.is_some_and(|n| n + 1 >= now)
    }
}

/// Give the box of a chat the keyboard when it is next drawn.
pub fn focus(app: &mut App, session: SessionId) {
    if let Some(chat) = app.feat.assistant.chat.chats.get_mut(&session) {
        chat.wants_focus = true;
    }
}

/// Put `text` behind what is written in the box, on a line of its own. The person sends it.
pub fn insert(app: &mut App, session: SessionId, text: &str) {
    let chat = app.feat.assistant.chat.chats.entry(session).or_default();
    if !chat.draft.is_empty() && !chat.draft.ends_with('\n') {
        chat.draft.push('\n');
    }
    chat.draft.push_str(text);
    (chat.at_end, chat.wants_focus) = (true, true);
}

fn read(app: &mut App, session_id: SessionId) {
    let chat = app.feat.assistant.chat.chats.entry(session_id).or_default();
    (chat.reading, chat.stale) = (true, false);
    app.hub.call::<ChatGet>(HostKey::Local, ChatRef { session_id }, move |app, res| {
        let st = &mut app.feat.assistant.chat;
        if res.as_ref().is_err_and(|e| e.code == codes::UNKNOWN_METHOD) {
            st.old_host = true;
        }
        if let Some(chat) = st.chats.get_mut(&session_id) {
            chat.read(res);
        }
    });
}

/// Run the conversation the other way from now on.
pub fn set_mode(app: &mut App, session_id: SessionId, mode: Mode, (cols, rows): (u16, u16)) {
    let Some(chat) = app.feat.assistant.chat.chats.get_mut(&session_id) else { return };
    if chat.changing || chat.view.as_ref().is_none_or(|v| v.mode == mode) {
        return;
    }
    chat.changing = true;
    let params = SetMode { session_id, mode, cols, rows };
    app.hub.call::<ChatMode>(HostKey::Local, params, move |app, res| {
        let Some(chat) = app.feat.assistant.chat.chats.get_mut(&session_id) else { return };
        chat.changing = false;
        match res {
            Ok(view) => {
                // The same items, run another way: not older than what is known.
                chat.view = Some(view);
                chat.to_end = true;
                chat.wants_focus = true;
            }
            Err(e) if e.code == codes::BUSY => app.toast_info(&e.message),
            Err(e) => app.toast_error(&format!("바꾸지 못했어요: {}", e.message)),
        }
    });
}

/// The way the conversation is changing to another mode right now.
pub fn changing(app: &App, session: SessionId) -> bool {
    app.feat.assistant.chat.chats.get(&session).is_some_and(|c| c.changing)
}

fn send(app: &mut App, session_id: SessionId, chat: &mut Chat) {
    if !chat.can_send() {
        return;
    }
    let images: Vec<ChatImage> = chat.images.iter().map(|a| a.image.clone()).collect();
    if let Err(e) = check_images(&images) {
        return app.toast_info(e);
    }
    let text = std::mem::take(&mut chat.draft).trim().to_string();
    let (epoch, after) = chat.view.as_ref().map(|v| (v.epoch, v.items.last().map_or(0, |i| i.id))).unwrap_or_default();
    chat.sending =
        Some(Sending { text: text.clone(), images: std::mem::take(&mut chat.images), epoch, after, taken: false });
    chat.to_end = true;
    app.hub.call::<ChatSend>(HostKey::Local, ChatMessage { session_id, text, images }, move |app, res| {
        let Some(chat) = app.feat.assistant.chat.chats.get_mut(&session_id) else { return };
        match res {
            // Its item comes as an event; after this read it is shown in any case.
            Ok(()) => {
                if let Some(sending) = &mut chat.sending {
                    sending.taken = true;
                    chat.stale = true;
                }
            }
            Err(e) => {
                // It is the person's: back into the box, before what was put there since.
                if let Some(mut sending) = chat.sending.take() {
                    sending.images.append(&mut chat.images);
                    chat.images = sending.images;
                    let since = std::mem::take(&mut chat.draft);
                    chat.at_end = true;
                    chat.draft = if since.is_empty() || sending.text.is_empty() {
                        sending.text + &since
                    } else {
                        format!("{}\n{since}", sending.text)
                    };
                }
                let text = format!("보내지 못했어요: {}", e.message);
                if e.code == codes::BUSY { app.toast_info(&text) } else { app.toast_error(&text) }
            }
        }
    });
}

/// The person's answer to a question of the CLI.
pub(super) fn answer(app: &mut App, params: ChatAnswer) {
    let (session, ask) = (params.session_id, params.ask);
    app.hub.call::<ChatAnswerAsk>(HostKey::Local, params, move |app, res| {
        let Err(e) = res else { return };
        cards::not_sent(&mut app.feat.assistant.strip, ask);
        if let Some(chat) = app.feat.assistant.chat.chats.get_mut(&session) {
            cards::not_sent(&mut chat.strip, ask);
            chat.choose.sent = false;
        }
        if e.code == codes::CONFLICT {
            app.toast_info(&e.message);
        } else {
            app.toast_error(&format!("답을 보내지 못했어요: {}", e.message));
        }
    });
}

fn stop(app: &mut App, session_id: SessionId) {
    app.hub.call::<ChatStop>(HostKey::Local, ChatRef { session_id }, |app, res| {
        if let Err(e) = res {
            app.toast_error(&format!("멈추지 못했어요: {}", e.message));
        }
    });
}

/// Until it is known how the conversation runs.
pub fn show_waiting(app: &mut App, ui: &mut egui::Ui, rect: Rect, session: SessionId) {
    let failed = app.feat.assistant.chat.chats.get(&session).and_then(|c| c.failed.as_ref()).map(|(e, _)| e.clone());
    if failed.is_some() {
        ui.ctx().request_repaint_after(RETRY);
    }
    let text = match failed {
        Some(e) => format!("대화를 불러오지 못했어요: {e}"),
        None => "대화를 불러오는 중…".into(),
    };
    ui.scope_builder(UiBuilder::new().max_rect(rect.shrink(20.0)), |ui| {
        ui.add(egui::Label::new(RichText::new(text).font(font(ty::BODY)).color(c::text_3())).wrap());
    });
}

/// The conversation, what waits for the person, and the box to write in, from top to bottom.
pub fn show(app: &mut App, ui: &mut egui::Ui, rect: Rect, conv: &SessionInfo, all: &[Card], place: Place) {
    let id = conv.session.id;
    let mut chat = app.feat.assistant.chat.chats.remove(&id).unwrap_or_default();
    chat.place = place;
    let session = place == Place::Session;
    if !std::mem::replace(&mut chat.known, true) && session {
        chat.wants_focus |= app.ui.focused_session() == Some((HostKey::Local, id));
    }
    if session {
        std::mem::swap(&mut app.feat.assistant.strip, &mut chat.strip);
    }
    ui.push_id(("assistant-chat", id), |ui| show_chat(app, ui, rect, conv, all, &mut chat));
    if session {
        std::mem::swap(&mut app.feat.assistant.strip, &mut chat.strip);
    }
    let pasted = if chat.focused { images::take_pasted(ui) } else { Vec::new() };
    app.feat.assistant.chat.chats.insert(id, chat);
    images::paste(app, id, pasted);
    seen(app, ui, conv);
}

fn show_chat(app: &mut App, ui: &mut egui::Ui, rect: Rect, conv: &SessionInfo, all: &[Card], chat: &mut Chat) {
    let id = conv.session.id;
    if chat.failed.is_some() {
        ui.ctx().request_repaint_after(RETRY);
    }
    ui.painter().rect_filled(rect, 0.0, c::doc());
    let ask = chat.asks().cloned();
    let permission = ask.as_ref().filter(|a| a.questions.is_empty());
    let asked = permission.map(|ask| Asked { session: id, tool: conv.session.tool, ask });
    cards::begin(app, all, permission.map(|a| a.id));
    let waiting: Vec<Card> = all.iter().filter(|c| c.status == CardStatus::Waiting).cloned().collect();

    let box_h = composer::height(ui, rect.width(), &chat.draft, !chat.images.is_empty()).min(rect.height());
    let (above, write) = cut(rect, box_h);
    let choice = ask.as_ref().filter(|a| !a.questions.is_empty());
    let (above, choice_at) = cut(above, choice.map_or(0.0, |a| chat.choose.height(a)).min(above.height() * 0.65));
    let (above, strip) = super::card_area(above, cards::height(app, &waiting, asked));

    let mut inner = ui.new_child(UiBuilder::new().max_rect(above).id_salt("conversation"));
    inner.set_clip_rect(above.intersect(ui.clip_rect()));
    rows::show(app, &mut inner, above, conv, all, chat);
    if strip.height() > 0.0 {
        cards::show(app, ui, strip, &waiting, asked);
    }
    if let Some(ask) = choice {
        chat.choose.show(app, ui, choice_at, id, conv.session.tool, ask);
    }
    chat.drawn = Some(ui.ctx().cumulative_frame_nr());
    match composer::show(app, ui, rect, write, chat, conv.session.tool, ask.is_some()) {
        Some(composer::Press::Send) => send(app, id, chat),
        Some(composer::Press::Stop) => stop(app, id),
        None => {}
    }
}

/// Take `height` off the bottom of `rect`.
fn cut(rect: Rect, height: f32) -> (Rect, Rect) {
    let at = rect.bottom() - height;
    (
        Rect::from_min_max(rect.min, Pos2::new(rect.right(), at)),
        Rect::from_min_max(Pos2::new(rect.left(), at), rect.max),
    )
}

/// An answer that ends before the person's eyes is not a new one.
fn seen(app: &mut App, ui: &egui::Ui, conv: &SessionInfo) {
    let live = crate::shell::data::live_of(app, HostKey::Local, conv);
    let key = ui.scope_id().with(("assistant-seen", conv.session.id));
    let told = ui.data(|d| d.get_temp::<bool>(key)).unwrap_or_default();
    let new = live.is_some_and(|l| l.unread) && ui.input(|i| i.focused);
    if new && !told {
        app.hub.call::<SessionsView>(HostKey::Local, View { id: conv.session.id, viewing: true }, |_, _| {});
    }
    if new != told {
        ui.data_mut(|d| d.insert_temp(key, new));
    }
}

/// A small button with a text, as used by the parts of the chat.
fn chip(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let button = egui::Button::new(RichText::new(text).font(font(12.5)).color(c::text_2()))
        .fill(c::row())
        .corner_radius(theme::size::RADIUS + 5)
        .min_size(Vec2::new(0.0, 28.0));
    ui.add(button)
}

#[cfg(test)]
pub(crate) mod tests;
