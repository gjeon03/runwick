use super::artifacts;
use crate::App;
use crate::client::HostKey;
use crate::state::WsKey;
use crate::theme::{self, c};
use crate::views::assistant::cards::inline;
use egui::{Frame, Id, Margin, RichText, ScrollArea, Ui};
use runwick_core::api::assistant::Card;
use runwick_core::api::records::*;
use runwick_core::api::sessions::{SessionId, SessionInfo, Tool};
use runwick_core::rpc::codes;
use std::collections::VecDeque;

#[derive(Clone, Default, PartialEq, Eq)]
struct Reader {
    before: VecDeque<ConversationCursor>,
    frozen: Option<ConversationCursor>,
    follow_latest: bool,
    full: Option<(MessageId, Role)>,
    offsets: VecDeque<u64>,
}

fn advance<T>(bookmarks: &mut VecDeque<T>, cursor: T) {
    // Positions only. Even after a long reading session, returning to the latest page remains one click away.
    if bookmarks.len() == 128 {
        bookmarks.pop_front();
    }
    bookmarks.push_back(cursor);
}

struct Origin<'a> {
    workspace: WsKey,
    session: &'a SessionInfo,
    root: Option<&'a str>,
    input_id: Id,
}

impl Origin<'_> {
    fn artifacts(&self, app: &mut App, ui: &mut Ui, text: &str) {
        artifacts::show(
            app,
            ui,
            self.workspace,
            text,
            self.root,
            self.session.session.origin_device.is_some(),
            self.input_id,
        );
    }
}

pub(super) fn show(app: &mut App, ui: &mut Ui, ws: WsKey, info: &SessionInfo, input_id: Id, cards: &[Card]) {
    let id = ui.scope_id().with(("reader", ws.host, info.session.id));
    let saved = ui.data(|d| d.get_temp::<Reader>(id)).unwrap_or_default();
    let mut reader = saved.clone();
    let workspaces = crate::shell::data::workspaces(app).data;
    let root = workspaces
        .as_ref()
        .and_then(|rows| crate::shell::data::find_ws(rows, &ws))
        .map(|w| w.path.as_str())
        .or_else(|| info.session.origin_device.is_none().then_some(info.session.cwd.as_str()));
    let origin = Origin { workspace: ws, session: info, root, input_id };
    if let Some((message, role)) = reader.full {
        full_message(app, ui, &origin, &mut reader, message, role);
    } else {
        messages(app, ui, &origin, id, &mut reader, cards);
    }
    if reader != saved {
        ui.data_mut(|d| d.insert_temp(id, reader));
        ui.ctx().request_repaint();
    }
}

/// Where the view keeps that the last page it drew of a dialogue has no place for cards: no
/// message, or a host that does not say when they were written.
fn placeless(host: HostKey, session: SessionId) -> Id {
    Id::unique(("conversation-without-cards", host, session))
}

pub(super) fn places_cards(ctx: &egui::Context, host: HostKey, session: SessionId) -> bool {
    !ctx.data(|d| d.get_temp::<bool>(placeless(host, session))).unwrap_or_default()
}

fn set_placeless(ui: &Ui, host: HostKey, session: SessionId, none: bool) {
    if places_cards(ui.ctx(), host, session) == none {
        ui.data_mut(|d| d.insert_temp(placeless(host, session), none));
        ui.ctx().request_repaint();
    }
}

fn messages(app: &mut App, ui: &mut Ui, origin: &Origin, id: Id, reader: &mut Reader, cards: &[Card]) {
    let (ws, info) = (origin.workspace, origin.session);
    let session_id = info.session.id;
    let before = reader.before.back().copied();
    let upper = before.or(reader.frozen);
    let q = app.hub.reading_page::<RecordsConversationPage>(
        ws.host,
        &ConversationQuery { session_id, before: upper, until: None },
    );
    if q.error.as_ref().is_some_and(|e| e.code == codes::UNKNOWN_METHOD) {
        set_placeless(ui, ws.host, session_id, true);
        compatibility(app, ui, ws, info);
        return;
    }
    if !app.hub.state(ws.host).is_connected() && q.data.is_some() {
        ui.weak("연결이 끊겼어요 · 마지막으로 읽은 대화");
    }
    if let Some(e) = &q.error {
        ui.colored_label(c::yellow(), format!("대화를 갱신하지 못했어요 · {}", e.message));
    }
    let Some(page) = q.data else {
        if q.error.is_none() {
            ui.weak(if app.hub.state(ws.host).is_connected() {
                "대화를 불러오는 중…"
            } else {
                "연결되면 대화를 불러와요"
            });
        }
        return;
    };
    let dated = !page.messages.is_empty() && page.messages.iter().all(|m| m.at.is_some());
    set_placeless(ui, ws.host, session_id, !dated);
    let cards = if dated { cards } else { &[] };
    let placed = inline::placed(&page, cards);
    if page.has_older || upper.is_some() {
        ui.horizontal(|ui| {
            if ui.add_enabled(page.has_older, egui::Button::new("이전 대화")).clicked()
                && let Some(first) = page.messages.first()
            {
                advance(&mut reader.before, ConversationCursor { seq: first.seq, id: first.id });
            }
            if before.is_some() && ui.button("다음 대화").clicked() {
                reader.before.pop_back();
            }
            if upper.is_some() && ui.button("최신 대화").clicked() {
                reader.before.clear();
                reader.frozen = None;
                reader.follow_latest = true;
            }
        });
    }
    if page.messages.is_empty() {
        let status =
            app.hub.query::<RecordsStatus>(ws.host, &StatusQuery { session_id: Some(session_id), project_id: None });
        let state = status.data.as_ref().and_then(|s| s.first()).map(|s| s.state);
        let text = match state {
            Some(CaptureState::Error) => "대화 기록을 읽지 못했어요. 세션 기록에서 수집 상태를 확인하세요.",
            Some(CaptureState::NoFile) => "이 세션의 대화 기록 파일을 찾지 못했어요.",
            Some(CaptureState::UpToDate) => "이 세션에 저장된 대화가 없어요.",
            _ if info.session.ended_at.is_some() || info.session.origin_device.is_some() => {
                "이 세션에 저장된 대화가 없어요."
            }
            _ => "아직 저장된 대화가 없어요. CLI와 대화하면 여기에 나타나요.",
        };
        Frame::new().inner_margin(12).show(ui, |ui| {
            ui.weak(text);
        });
        return;
    }
    let scroll =
        ScrollArea::vertical().id_salt((id, before)).stick_to_bottom(before.is_none()).auto_shrink([false, false]);
    let jump_to_end = upper.is_none() && std::mem::take(&mut reader.follow_latest);
    let drawn = scroll.show(ui, |ui| {
        inline::show(app, ui, &placed[0], cards);
        for (m, below) in page.messages.iter().zip(&placed[1..]) {
            ui.push_id(m.id, |ui| {
                message(app, ui, origin, m.role, &m.text);
                if m.truncated {
                    Frame::new().inner_margin(Margin { left: 12, right: 12, top: 0, bottom: 8 }).show(ui, |ui| {
                        if ui.button("메시지 전문 읽기").clicked() {
                            reader.full = Some((m.id, m.role));
                            reader.offsets.clear();
                        }
                    });
                }
                inline::show(app, ui, below, cards);
                ui.separator();
            });
        }
        if jump_to_end {
            ui.scroll_to_cursor(Some(egui::Align::Max));
        }
    });
    if !jump_to_end
        && before.is_none()
        && reader.before.is_empty()
        && !reader.follow_latest
        && app.hub.state(ws.host).is_connected()
    {
        let remaining = drawn.content_size.y - drawn.inner_rect.height() - drawn.state.clamped_offset().y;
        if remaining <= 2.0 {
            reader.frozen = None;
        } else if reader.frozen.is_none()
            && let Some(last) = page.messages.last()
        {
            // Preserve the visible page when a new turn would displace its oldest row.
            reader.frozen = exclusive_successor(last.seq, last.id);
        }
    }
}

fn exclusive_successor(seq: i64, id: MessageId) -> Option<ConversationCursor> {
    if let Some(next) = id.as_u128().checked_add(1) {
        Some(ConversationCursor { seq, id: MessageId::from_u128(next) })
    } else {
        seq.checked_add(1).map(|seq| ConversationCursor { seq, id: MessageId::nil() })
    }
}

fn full_message(app: &mut App, ui: &mut Ui, origin: &Origin, reader: &mut Reader, message_id: MessageId, role: Role) {
    let (ws, info) = (origin.workspace, origin.session);
    let offset = reader.offsets.back().copied().unwrap_or(0);
    let q = app.hub.reading_page::<RecordsMessageTextPage>(
        ws.host,
        &MessageTextQuery { session_id: info.session.id, id: message_id, offset },
    );
    ui.horizontal_wrapped(|ui| {
        if ui.button("대화로 돌아가기").clicked() {
            reader.full = None;
            reader.offsets.clear();
        }
        if offset > 0 && ui.button("앞부분").clicked() {
            reader.offsets.pop_back();
        }
        if let Some(next) = q.data.as_ref().and_then(|p| p.next_offset)
            && ui.button("뒷부분").clicked()
        {
            advance(&mut reader.offsets, next);
        }
    });
    if let Some(e) = q.error {
        ui.colored_label(c::yellow(), format!("전문을 갱신하지 못했어요 · {}", e.message));
    }
    if let Some(page) = q.data {
        ScrollArea::vertical().id_salt(("full", ws, message_id, offset)).show(ui, |ui| {
            Frame::new().inner_margin(12).show(ui, |ui| {
                ui.label(
                    RichText::new(if role == Role::User { "나" } else { info.session.tool.label() })
                        .font(theme::semibold(12.0)),
                );
                body(ui, role, &page.text, theme::mono(13.0));
                origin.artifacts(app, ui, &page.text);
            });
        });
    } else {
        ui.weak(if app.hub.state(ws.host).is_connected() {
            "전문을 불러오는 중…"
        } else {
            "연결되면 전문을 불러와요"
        });
    }
}

/// An answer with its formatting; what the person sent as it was written, in `font`.
fn body(ui: &mut Ui, role: Role, text: &str, font: egui::FontId) {
    if role == Role::Assistant {
        ui.scope(|ui| super::markdown::show(ui, text));
    } else {
        ui.add(egui::Label::new(RichText::new(text).font(font).color(c::text())).selectable(true).wrap());
    }
}

fn message(app: &mut App, ui: &mut Ui, origin: &Origin, role: Role, text: &str) {
    let info = origin.session;
    let (name, color) = if role == Role::User {
        ("나", c::text_2())
    } else {
        (info.session.tool.label(), if info.session.tool == Tool::Claude { c::claude() } else { c::codex() })
    };
    Frame::new().inner_margin(Margin::symmetric(12, 7)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new(name).font(theme::semibold(12.0)).color(color));
        body(ui, role, text, theme::font(14.0));
        origin.artifacts(app, ui, text);
    });
}

// A new window can be attached to an older host with live runs. Leave upgrading to the
// person; reading the existing record is an explicit action with the old host's semantics.
fn compatibility(app: &mut App, ui: &mut Ui, ws: WsKey, info: &SessionInfo) {
    Frame::new().inner_margin(12).show(ui, |ui| {
        ui.label("이 실행 관리자는 대화 보기를 지원하기 전 버전이에요.");
        ui.weak(if ws.host == HostKey::Local {
            "상단의 업데이트 적용에서 실행 중인 작업을 확인할 수 있어요."
        } else {
            "해당 기기의 실행 관리자를 업데이트하면 대화 보기를 쓸 수 있어요."
        });
        if ui.button("기존 세션 기록 열기").clicked() {
            let kind =
                crate::state::TabKind::Record { host: ws.host, anchor: Anchor::SessionEnd { id: info.session.id } };
            // The assistant can be drawn outside a project. Show its record in the visible workroom.
            crate::shell::actions::open_center_tab(app, kind);
        }
    });
}
