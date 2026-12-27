//! 터미널 대화 가져오기: choose a conversation of an ordinary terminal and continue it here, and
//! the cards of the ones that wait (for the person, or for the terminal's CLI to end).
//! The host does the work (`docs/session-import.md`); only this computer's conversations.

use super::{actions, data, modal, widgets};
use crate::App;
use crate::client::HostKey;
use crate::state::{Modal, WsKey};
use crate::terminal::verify;
use crate::theme::{self, c, font, medium, ty};
use egui::{Align2, CornerRadius, Key, Modifiers, Pos2, Rect, RichText, Vec2};
use runwick_core::api::import::*;
use runwick_core::api::projects::ById;
use runwick_core::api::sessions::{SessionId, SessionsGet, Tool};
use runwick_core::rpc::{RpcError, codes};
use std::collections::HashSet;
use uuid::Uuid;

const OLD_HOST: &str = "실행 관리자가 이전 버전이에요. 업데이트 적용 후 다시 해 주세요";
/// More cards wait until these are answered.
const MAX_CARDS: usize = 3;

#[derive(Default)]
pub struct State {
    ws: Option<WsKey>,
    /// `None` while the host is looking.
    found: Option<Vec<Found>>,
    search: String,
    selected: usize,
    focus: bool,
    /// The conversation being opened.
    busy: Option<String>,
    error: Option<String>,
    /// Imports this window is answering or taking note of now.
    handling: HashSet<Uuid>,
}

/// The dialog for the selected workspace of this computer.
pub fn available(app: &App) -> bool {
    app.ui.selected_ws.is_some_and(|ws| ws.host == HostKey::Local)
}

pub fn open(app: &mut App) {
    let Some(ws) = app.ui.selected_ws.filter(|_| available(app)) else {
        app.toast_info("이 컴퓨터의 프로젝트를 고른 다음 가져올 수 있어요");
        return;
    };
    let handling = std::mem::take(&mut app.shell.import.handling);
    app.shell.import = State { ws: Some(ws), focus: true, handling, ..Default::default() };
    app.ui.modal = Some(Modal::Import);
    app.hub.call::<ImportFind>(HostKey::Local, InWorkspace { workspace_id: ws.id }, move |app, res| {
        let st = &mut app.shell.import;
        if st.ws != Some(ws) {
            return;
        }
        match res {
            Ok(list) => st.found = Some(list),
            Err(e) => {
                st.found = Some(Vec::new());
                st.error = Some(explain(e));
            }
        }
    });
}

/// Answers that were on their way are lost with the connection.
pub fn on_connected(app: &mut App) {
    app.shell.import.handling.clear();
}

fn explain(e: RpcError) -> String {
    if e.code == codes::UNKNOWN_METHOD { OLD_HOST.into() } else { e.message }
}

fn matching(found: &[Found], search: &str) -> Vec<Found> {
    let search = search.trim().to_lowercase();
    let hit = |f: &&Found| format!("{} {} {}", f.title, f.cwd, f.tool.label()).to_lowercase().contains(&search);
    found.iter().filter(hit).cloned().collect()
}

/// What sets a row apart: where the conversation is now.
fn note(f: &Found) -> Option<(&'static str, egui::Color32)> {
    match (f.session, f.running) {
        (Some(_), _) => Some(("이미 Runwick에 있음", c::TEXT_3)),
        (None, Running::Yes) => Some(("● 터미널에서 실행 중", c::MINT)),
        (None, Running::Unknown) => Some(("실행 중인지 알 수 없음", c::YELLOW)),
        (None, Running::No) => None,
    }
}

fn button_label(f: Option<&Found>) -> &'static str {
    if f.is_some_and(|f| f.session.is_some()) { "그 세션 열기" } else { "가져와서 이어하기" }
}

/// Draw the dialog; false when it should close.
pub fn show_dialog(app: &mut App, ctx: &egui::Context) -> bool {
    let composing = app.shell.keys.composing;
    let (down, up, enter) = if composing {
        (false, false, false)
    } else {
        ctx.input_mut(|i| {
            let mut take = |key| i.consume_key(Modifiers::NONE, key);
            (take(Key::ArrowDown), take(Key::ArrowUp), take(Key::Enter))
        })
    };
    let st = &mut app.shell.import;
    let Some(ws) = st.ws else { return false };
    let list = matching(st.found.as_deref().unwrap_or_default(), &st.search);
    let last = list.len().saturating_sub(1);
    st.selected = match (down, up) {
        (true, _) => (st.selected + 1).min(last),
        (_, true) => st.selected.saturating_sub(1),
        _ => st.selected.min(last),
    };
    let focus = std::mem::take(&mut st.focus);
    let (mut go, mut cancel) = (enter, false);
    let ((), close) = modal::dialog(ctx, "import", 520.0, |ui| {
        modal::dialog_title(
            ui,
            "터미널 대화 가져오기",
            Some(
                "이 폴더에서 Claude Code나 Codex로 나눈 대화를 Runwick에서 그대로 이어가요. 원래 기록은 바뀌지 않아요.",
            ),
        );
        let id = ui.scope_id().with("import-search");
        let field = theme::search_field(ui, &mut st.search, "대화 검색", id, 32.0);
        if focus {
            field.request_focus();
        }
        if field.changed() {
            st.selected = 0;
        }
        // Searching does not change the height: the dialog would move under the pointer.
        let rows = st.found.as_ref().map_or(0, Vec::len) as f32 * 45.0;
        let height = rows.min(ctx.content_rect().height() - 300.0).clamp(90.0, 380.0);
        egui::ScrollArea::vertical().id_salt("import-list").max_height(height).auto_shrink([false, false]).show(
            ui,
            |ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                for (i, f) in list.iter().enumerate() {
                    let resp = found_row(ui, f, i == st.selected);
                    if (up || down) && i == st.selected {
                        resp.scroll_to_me(None);
                    }
                    if resp.clicked() {
                        st.selected = i;
                    }
                    if resp.double_clicked() {
                        go = true;
                    }
                }
                if st.found.is_none() {
                    widgets::empty_note(ui, "대화를 찾는 중…");
                } else if list.is_empty() && st.error.is_none() {
                    let searching = !st.search.trim().is_empty();
                    widgets::empty_note(
                        ui,
                        if searching {
                            "찾는 대화가 없어요"
                        } else {
                            "이 폴더에서 나눈 터미널 대화가 없어요"
                        },
                    );
                }
            },
        );
        if let Some(e) = &st.error {
            ui.add(egui::Label::new(RichText::new(e).font(font(ty::SMALL)).color(c::ROSE)).wrap());
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let picked = list.get(st.selected);
            let label = if st.busy.is_some() { "여는 중…" } else { button_label(picked) };
            let ready = picked.is_some() && st.busy.is_none();
            let b = ui.add_enabled_ui(ready, |ui| theme::primary_button(ui, label)).inner;
            verify::target("import-open", b.rect);
            go |= b.clicked();
            cancel = theme::secondary_button(ui, "취소").clicked();
        });
    });
    if go
        && app.shell.import.busy.is_none()
        && let Some(f) = list.get(app.shell.import.selected)
    {
        begin(app, ws, f.clone());
    }
    !cancel && (composing || !close)
}

fn begin(app: &mut App, ws: WsKey, f: Found) {
    let chat = crate::views::assistant::chat::for_new(app, HostKey::Local, f.tool);
    app.shell.import.busy = Some(f.conversation.clone());
    app.shell.import.error = None;
    let p = ImportStart { workspace_id: ws.id, tool: f.tool, conversation: f.conversation.clone(), chat };
    app.hub.call::<ImportOpen>(HostKey::Local, p, move |app, res| {
        let st = &mut app.shell.import;
        // Another dialog was opened meanwhile.
        let same = st.busy.as_ref() == Some(&f.conversation);
        if same {
            st.busy = None;
        }
        let shown = same && app.ui.modal == Some(Modal::Import);
        match res {
            Ok(i) => {
                if shown {
                    app.ui.modal = None;
                }
                // Anything but an opened session goes on in its card.
                if let Step::Opened { session } = i.step {
                    show_session(app, session);
                }
            }
            Err(e) if shown => app.shell.import.error = Some(explain(e)),
            Err(e) => app.toast_error(&format!("대화를 가져오지 못했어요: {}", explain(e))),
        }
    });
}

fn show_session(app: &mut App, id: SessionId) {
    app.hub.call::<SessionsGet>(HostKey::Local, ById { id }, move |app, res| match res {
        Ok(s) if app.ui.gathering => super::gather::add(app, HostKey::Local, s.session.id),
        Ok(s) => {
            let ws = WsKey { host: HostKey::Local, id: s.session.workspace_id };
            actions::open_session(app, s.session.project_id, ws, s.session.id, false);
        }
        Err(e) => app.toast_error(&format!("가져온 세션을 열지 못했어요: {}", e.message)),
    });
}

fn found_row(ui: &mut egui::Ui, f: &Found, selected: bool) -> egui::Response {
    let resp = widgets::row(ui, 44.0, selected, &format!("{} {}", f.tool.label(), f.title));
    let r = resp.rect;
    let badge = Rect::from_min_size(Pos2::new(r.left() + 8.0, r.top() + 12.0), Vec2::splat(20.0));
    theme::paint_tool_badge(ui.painter(), badge, f.tool, c::CONTROL);
    let mut right = r.right() - 10.0;
    if let Some((text, color)) = note(f) {
        let at = Pos2::new(right, r.center().y);
        right = ui.painter().text(at, Align2::RIGHT_CENTER, text, font(11.5), color).left() - 10.0;
    }
    let left = badge.right() + 8.0;
    let line = |y: f32| Rect::from_min_size(Pos2::new(left, y), Vec2::new((right - left).max(40.0), 18.0));
    widgets::paint_clipped(ui, line(r.top() + 5.0), &f.title, font(13.0), c::TEXT_STRONG, true);
    let meta = format!("{} · {}", data::ago(f.last_active_at), data::tilde(&f.cwd));
    widgets::paint_clipped(ui, line(r.top() + 23.0), &meta, font(11.5), c::TEXT_3, true);
    verify::target(&format!("import:{}", f.title), r);
    resp
}

// ---------------------------------------------------------------------------------------------
// Cards

/// What a card says and offers.
struct Card {
    title: String,
    text: String,
    no: &'static str,
    /// Label, and whether accepting says that the terminal's CLI ended.
    yes: Option<(&'static str, bool)>,
}

fn card(i: &Import) -> Option<Card> {
    let tool = i.tool.label();
    Some(match &i.step {
        Step::Asking => Card {
            title: format!("터미널의 {tool} 대화를 가져올까요?"),
            text: if i.workspace_id.is_some() {
                "가져오면 터미널에서 대화를 끝낸 뒤 여기서 이어져요.".into()
            } else {
                format!("Runwick에 없는 폴더예요. 가져오면 {} 폴더를 프로젝트로 추가해요.", data::tilde(&i.folder))
            },
            no: "거절",
            yes: Some(("가져오기", false)),
        },
        Step::Waiting => Card {
            title: "터미널에서 끝나기를 기다려요".into(),
            text: if i.tool == Tool::Codex {
                // Its background server keeps the conversation a minute longer.
                "터미널에서 이 대화를 끝내면(/exit) 1분쯤 뒤 여기서 열려요. Codex가 대화를 정리하는 시간이에요.".into()
            } else {
                "터미널에서 이 대화를 끝내면(/exit) 바로 여기서 열려요.".into()
            },
            no: "취소",
            yes: None,
        },
        Step::Unsure => Card {
            title: "터미널에서 이 대화를 끝냈나요?".into(),
            text: format!(
                "{tool}에서 이 대화를 아직 쓰고 있는지 확인할 수 없어요. 두 곳에서 함께 쓰면 기록이 엉킬 수 있으니 끝낸 뒤 열어 주세요."
            ),
            no: "취소",
            yes: Some(("끝냈어요, 열기", true)),
        },
        Step::Opening => Card {
            title: "대화를 여는 중이에요".into(),
            text: "CLI가 준비되면 바로 보여 드려요.".into(),
            no: "취소",
            yes: None,
        },
        Step::Failed { reason } => {
            Card { title: "대화를 가져오지 못했어요".into(), text: reason.clone(), no: "닫기", yes: None }
        }
        Step::Opened { .. } => return None,
    })
}

/// Cards of waiting imports, at the top right below the tabs and their menus; one that finished opens its session
/// in the first window that takes note of it.
pub fn show_cards(app: &mut App, ctx: &egui::Context) {
    let Some(list) = app.hub.query::<ImportPending>(HostKey::Local, &()).data else { return };
    app.shell.import.handling.retain(|id| list.iter().any(|i| i.id == *id));
    for i in list.iter() {
        if let Step::Opened { session } = i.step
            && app.shell.import.handling.insert(i.id)
        {
            dismiss(app, i.id, Some(session));
        }
    }
    // The dialog says it itself.
    let opening = app.shell.import.busy.clone();
    let told = |i: &Import| i.step == Step::Opening && opening.as_ref() == Some(&i.conversation);
    let cards: Vec<_> = list.iter().filter(|i| !told(i)).filter_map(|i| Some((i, card(i)?))).take(MAX_CARDS).collect();
    if cards.is_empty() {
        return;
    }
    let mut answer = None;
    egui::Area::new(egui::Id::unique("import-cards"))
        // Menus and dialogs stay above.
        .order(egui::Order::Middle)
        .anchor(Align2::RIGHT_TOP, Vec2::new(-16.0, 104.0))
        .show(ctx, |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            for (i, card) in &cards {
                let busy = app.shell.import.handling.contains(&i.id);
                if let Some(yes) = draw(ui, i, card, busy) {
                    answer = Some(((*i).clone(), yes.then_some(card.yes).flatten()));
                }
            }
        });
    match answer {
        Some((i, Some((_, ended)))) => accept(app, i, ended),
        Some((i, None)) => {
            app.shell.import.handling.insert(i.id);
            dismiss(app, i.id, None);
        }
        None => {}
    }
}

/// `Some(true)`: accepted, `Some(false)`: the other button.
fn draw(ui: &mut egui::Ui, i: &Import, card: &Card, busy: bool) -> Option<bool> {
    let mut answer = None;
    egui::Frame::new()
        .fill(c::PANEL_2)
        .stroke(egui::Stroke::new(1.0, c::LINE_STRONG))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(egui::Margin::same(14))
        .shadow(egui::epaint::Shadow {
            offset: [0, 8],
            blur: 24,
            spread: 0,
            color: egui::Color32::from_black_alpha(110),
        })
        .show(ui, |ui| {
            ui.set_width(330.0);
            ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);
            ui.label(RichText::new(&card.title).font(medium(13.5)).color(c::TEXT_STRONG));
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(Vec2::splat(18.0), egui::Sense::hover());
                theme::paint_tool_badge(ui.painter(), r, i.tool, c::CONTROL);
                ui.add(egui::Label::new(RichText::new(&i.title).font(font(13.0)).color(c::TEXT)).truncate());
            });
            ui.add(
                egui::Label::new(RichText::new(data::tilde(&i.cwd)).font(font(ty::SMALL)).color(c::TEXT_3)).truncate(),
            );
            ui.add(egui::Label::new(RichText::new(&card.text).font(font(12.5)).color(c::TEXT_2)).wrap());
            // A row of its own height: the layout alone would take all that is left of the window.
            let row = Vec2::new(ui.available_width(), ui.spacing().interact_size.y);
            ui.allocate_ui_with_layout(row, egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_enabled_ui(!busy, |ui| {
                    if let Some((label, _)) = card.yes {
                        let b = theme::primary_button(ui, label);
                        verify::target("import-accept", b.rect);
                        if b.clicked() {
                            answer = Some(true);
                        }
                    }
                    let b = theme::secondary_button(ui, card.no);
                    verify::target("import-dismiss", b.rect);
                    if b.clicked() {
                        answer = Some(false);
                    }
                });
            });
        });
    answer
}

fn accept(app: &mut App, i: Import, ended: bool) {
    app.shell.import.handling.insert(i.id);
    let chat = crate::views::assistant::chat::for_new(app, HostKey::Local, i.tool);
    app.hub.call::<ImportAccept>(HostKey::Local, Accept { id: i.id, chat, ended }, move |app, res| {
        app.shell.import.handling.remove(&i.id);
        match res {
            Ok(Import { step: Step::Opened { session }, .. }) => show_session(app, session),
            Ok(_) => {}
            Err(e) => app.toast_error(&format!("대화를 가져오지 못했어요: {}", explain(e))),
        }
    });
}

fn dismiss(app: &mut App, id: Uuid, session: Option<SessionId>) {
    app.hub.call::<ImportDismiss>(HostKey::Local, ById { id }, move |app, res| match (res, session) {
        (Ok(true), Some(session)) => show_session(app, session),
        (Ok(_), _) => {}
        // An opened one is tried again after the next connection ([`on_connected`]), not every frame.
        (Err(_), Some(_)) => {}
        (Err(e), None) => {
            app.shell.import.handling.remove(&id);
            app.toast_error(&e.message);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(title: &str, running: Running, session: Option<SessionId>) -> Found {
        Found {
            tool: Tool::Claude,
            conversation: Uuid::new_v4().to_string(),
            title: title.into(),
            cwd: "/w/shop".into(),
            last_active_at: runwick_core::now(),
            running,
            session,
        }
    }

    fn import(step: Step, known: bool) -> Import {
        Import {
            id: Uuid::new_v4(),
            tool: Tool::Claude,
            conversation: "c".into(),
            title: "로그인 고치기".into(),
            cwd: "/w/shop/web".into(),
            workspace_id: known.then(Uuid::new_v4),
            folder: "/w/shop".into(),
            step,
        }
    }

    struct Screen(egui::Context, App);

    impl Screen {
        fn new() -> Self {
            let ctx = egui::Context::default();
            crate::theme::install_fonts(&ctx);
            let app = App::offline(&ctx);
            Self(ctx, app)
        }

        fn texts(&mut self) -> String {
            let screen_rect = Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 800.0)));
            let ctx = self.0.clone();
            let app = &mut self.1;
            let mut all = String::new();
            // An area needs one frame to know its size.
            for _ in 0..3 {
                let mut out = self.0.run_ui(egui::RawInput { screen_rect, ..Default::default() }, |_| {
                    show_cards(app, &ctx);
                    modal::show_container(app, &ctx);
                });
                out.textures_delta.clear();
                all.clear();
                out.shapes.iter().for_each(|s| collect(&s.shape, &mut all));
            }
            all
        }
    }

    fn collect(shape: &egui::Shape, out: &mut String) {
        match shape {
            egui::Shape::Text(t) => {
                out.push_str(&t.galley.job.text);
                out.push('\n');
            }
            egui::Shape::Vec(v) => v.iter().for_each(|s| collect(s, out)),
            _ => {}
        }
    }

    #[test]
    fn the_dialog_says_where_each_conversation_is() {
        let mut s = Screen::new();
        let ws = WsKey { host: HostKey::Local, id: Uuid::new_v4() };
        s.1.ui.selected_ws = Some(ws);
        open(&mut s.1);
        assert!(s.texts().contains("대화를 찾는 중…"));
        s.1.shell.import.found = Some(vec![
            found("하나", Running::Yes, None),
            found("둘", Running::No, Some(Uuid::new_v4())),
            found("셋", Running::Unknown, None),
        ]);
        let texts = s.texts();
        for expected in
            ["하나", "● 터미널에서 실행 중", "이미 Runwick에 있음", "실행 중인지 알 수 없음", "가져와서 이어하기"]
        {
            assert!(texts.contains(expected), "{expected} in {texts}");
        }
        s.1.shell.import.search = "둘".into();
        let texts = s.texts();
        assert!(!texts.contains("하나") && texts.contains("그 세션 열기"), "{texts}");
        s.1.shell.import.search = "없는 말".into();
        assert!(s.texts().contains("찾는 대화가 없어요"));
    }

    #[test]
    fn it_needs_a_project_of_this_computer() {
        let mut s = Screen::new();
        s.1.ui.selected_ws = Some(WsKey { host: HostKey::Device(Uuid::new_v4()), id: Uuid::new_v4() });
        open(&mut s.1);
        assert_eq!(s.1.ui.modal, None);
    }

    #[test]
    fn a_card_is_as_high_as_what_it_says() {
        let mut s = Screen::new();
        s.1.hub.seed::<ImportPending>(HostKey::Local, &(), vec![import(Step::Waiting, true)]);
        s.texts();
        let r = s.0.memory(|m| m.area_rect(egui::Id::unique("import-cards"))).unwrap();
        assert!(r.top() >= 100.0 && r.height() < 220.0, "{r:?}");
    }

    #[test]
    fn cards_ask_and_tell_what_happens_next() {
        let mut s = Screen::new();
        let mut shows = |i: Import| {
            s.1.hub.seed::<ImportPending>(HostKey::Local, &(), vec![i]);
            s.texts()
        };
        let known = shows(import(Step::Asking, true));
        assert!(
            known.contains("가져올까요?") && known.contains("거절") && !known.contains("프로젝트로 추가"),
            "{known}"
        );
        let unknown = shows(import(Step::Asking, false));
        assert!(unknown.contains("/w/shop 폴더를 프로젝트로 추가"), "{unknown}");
        let waiting = shows(import(Step::Waiting, true));
        assert!(waiting.contains("/exit") && !waiting.contains("가져오기"), "{waiting}");
        let codex = shows(Import { tool: Tool::Codex, ..import(Step::Waiting, true) });
        assert!(codex.contains("1분쯤 뒤"), "{codex}");
        assert!(shows(import(Step::Unsure, true)).contains("끝냈어요, 열기"));
        assert!(shows(import(Step::Failed { reason: "이유".into() }, true)).contains("이유"));
        assert!(shows(import(Step::Opening, true)).contains("여는 중"));
        s.1.shell.import.busy = Some("c".into());
        s.1.hub.seed::<ImportPending>(HostKey::Local, &(), vec![import(Step::Opening, true)]);
        assert!(!s.texts().contains("여는 중이에요"), "the dialog says it");
        s.1.shell.import.busy = None;
        let mut shows = |i: Import| {
            s.1.hub.seed::<ImportPending>(HostKey::Local, &(), vec![i]);
            s.texts()
        };
        assert_eq!(shows(import(Step::Opened { session: Uuid::new_v4() }, true)), "", "its session opens instead");
    }
}
