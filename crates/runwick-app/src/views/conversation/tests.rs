use super::*;
use crate::state::UiState;
use egui::{Event, FullOutput, PointerButton, Pos2, Shape};
use runwick_core::api::records::*;
use runwick_core::api::sessions::{SessionInfo, Tool};
use uuid::Uuid;

fn seed(app: &mut App, host: HostKey, id: Uuid, tool: Tool, text: &str) {
    let info: SessionInfo = serde_json::from_value(serde_json::json!({
        "session": { "id": id, "project_id": id, "workspace_id": id, "title": "fixture", "title_user_set": false,
        "tool": tool, "cwd": "/fixture", "created_at": "2026-01-01T00:00:00Z", "hidden": false, "archived": false, "env_version": 0 },
        "has_messages": true, "live": null
    })).unwrap();
    app.hub.seed::<SessionsGet>(host, &ById { id }, info);
    app.hub.seed::<RecordsConversationPage>(
        host,
        &ConversationQuery { session_id: id, before: None, until: None },
        ConversationPage {
            has_older: false,
            next_at: None,
            messages: vec![ConversationMessage {
                id: Uuid::new_v4(),
                seq: 1,
                role: Role::Assistant,
                text: text.into(),
                truncated: false,
                at: None,
            }],
        },
    );
}

fn frame(ctx: &egui::Context, app: &mut App, host: HostKey, session: Uuid, events: Vec<Event>) -> FullOutput {
    let mut output = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(390.0, 440.0))),
            events,
            ..Default::default()
        },
        |ui| {
            show(app, ui, host, session, true);
        },
    );
    output.textures_delta.clear();
    output
}

fn label(f: &FullOutput, text: &str) -> Option<Pos2> {
    f.shapes.iter().find_map(|s| match &s.shape {
        Shape::Text(t) if t.galley.text() == text => Some(t.pos + t.galley.size() / 2.0),
        _ => None,
    })
}

fn click(ctx: &egui::Context, app: &mut App, host: HostKey, session: Uuid, at: Pos2) -> FullOutput {
    let button = |pressed| Event::PointerButton {
        pos: at,
        button: PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    };
    frame(ctx, app, host, session, vec![Event::PointerMoved(at)]);
    frame(ctx, app, host, session, vec![button(true)]);
    frame(ctx, app, host, session, vec![button(false)]);
    frame(ctx, app, host, session, vec![])
}

#[test]
fn claude_and_codex_keep_separate_views_for_the_same_id_on_two_hosts() {
    for tool in [Tool::Claude, Tool::Codex] {
        let ctx = egui::Context::default();
        let mut app = App::offline(&ctx);
        let local = HostKey::Local;
        let remote = HostKey::Device(Uuid::new_v4());
        let id = Uuid::new_v4();
        for (host, text) in [(local, "local transcript"), (remote, "remote transcript")] {
            seed(&mut app, host, id, tool, text);
        }
        let local_view = frame(&ctx, &mut app, local, id, vec![]);
        let local_chat = click(&ctx, &mut app, local, id, label(&local_view, "대화").unwrap());
        assert!(label(&local_chat, "local transcript").is_some());
        assert!(label(&local_chat, "remote transcript").is_none());
        let remote_view = frame(&ctx, &mut app, remote, id, vec![]);
        assert!(label(&remote_view, "remote transcript").is_none());
        let remote_chat = click(&ctx, &mut app, remote, id, label(&remote_view, "대화").unwrap());
        assert!(label(&remote_chat, "remote transcript").is_some());
        assert!(label(&remote_chat, "local transcript").is_none());
        let restored = click(&ctx, &mut app, remote, id, label(&remote_chat, "터미널").unwrap());
        assert!(label(&restored, "remote transcript").is_none());
        let ui: UiState = serde_json::from_value(serde_json::to_value(&app.ui).unwrap()).unwrap();
        assert!(ui.shows_conversation((local, id)));
        assert!(!ui.shows_conversation((remote, id)));
    }
}

#[test]
fn applying_to_all_reaches_future_sessions_and_keeps_shell_interactive() {
    let ctx = egui::Context::default();
    let mut app = App::offline(&ctx);
    let host = HostKey::Local;
    let id = Uuid::new_v4();
    seed(&mut app, host, id, Tool::Claude, "first");
    let terminal = frame(&ctx, &mut app, host, id, vec![]);
    let chat = click(&ctx, &mut app, host, id, label(&terminal, "대화").unwrap());
    click(&ctx, &mut app, host, id, label(&chat, "모든 세션에 적용").unwrap());
    assert!(app.ui.conversation_default);
    assert!(app.ui.alternate_session_views.is_empty());
    let future = Uuid::new_v4();
    seed(&mut app, host, future, Tool::Codex, "future");
    assert!(label(&frame(&ctx, &mut app, host, future, vec![]), "future").is_some());
    let shell = Uuid::new_v4();
    seed(&mut app, host, shell, Tool::Shell, "unused");
    let view = frame(&ctx, &mut app, host, shell, vec![]);
    assert!(label(&view, "대화").is_none());
    assert!(label(&view, "unused").is_none());
}

#[test]
fn closing_a_file_preview_returns_to_its_source_tab_and_keeps_the_split() {
    let mut ui = UiState::default();
    let tab_ws = WsKey { host: HostKey::Local, id: Uuid::new_v4() };
    let file_ws = WsKey { host: HostKey::Device(Uuid::new_v4()), id: Uuid::new_v4() };
    ui.selected_ws = Some(tab_ws);
    let source = ui.open_tab(tab_ws, crate::state::TabKind::Terminal { host: tab_ws.host, session: Uuid::new_v4() });
    let neighbor = ui.open_tab(tab_ws, crate::state::TabKind::Start);
    let set = ui.tabset_mut(&tab_ws);
    set.select_tab(source);
    let first = set.focused_pane.unwrap();
    let box_size = Rect::from_min_size(Pos2::ZERO, egui::vec2(1200.0, 800.0));
    set.split_tab(neighbor, first, crate::state::layout::Direction::Right, box_size, egui::vec2(180.0, 100.0)).unwrap();
    set.focused_pane = Some(first);
    ui.open_file_preview(file_ws, "README.md");
    let preview = ui.tabset(&tab_ws).unwrap().focused_tab().unwrap();
    assert!(matches!(ui.focused_tab().map(|t| &t.kind), Some(crate::state::TabKind::Doc { ws, .. }) if *ws == file_ws));
    ui.close_tab(&tab_ws, preview);
    let set = ui.tabset(&tab_ws).unwrap();
    assert_eq!(set.focused_tab(), Some(source));
    assert_eq!(set.pane_tab(first), Some(source));
    assert_eq!(set.pane_count(), 2);
}

#[test]
fn a_file_opens_above_an_assistant_with_no_selected_workspace_or_a_worker_elsewhere() {
    let ctx = egui::Context::default();
    let mut app = App::offline(&ctx);
    let ws = WsKey { host: HostKey::Local, id: Uuid::new_v4() };
    for worker in [false, true] {
        if worker {
            app.ui.selected_ws = Some(WsKey { host: HostKey::Local, id: Uuid::new_v4() });
            crate::views::collab::open_worker(&mut app, HostKey::Local, Uuid::new_v4());
        }
        crate::views::docs::open_preview(&mut app, ws, "file.md", false);
        assert!(
            matches!(&app.ui.modal, Some(crate::state::Modal::FilePreview { ws: file_ws, path }) if *file_ws == ws && path == "file.md")
        );
        assert!(app.ui.tabset(&ws).is_none());
        app.ui.modal = None;
    }
}

/// Every text on screen and where its ink is.
fn texts(f: &FullOutput) -> Vec<(String, Rect)> {
    fn walk(shape: &Shape, clip: Rect, out: &mut Vec<(String, Rect)>) {
        match shape {
            Shape::Text(t) if clip.intersects(t.visual_bounding_rect()) => {
                out.push((t.galley.text().to_string(), t.visual_bounding_rect()));
            }
            Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, clip, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    f.shapes.iter().for_each(|s| walk(&s.shape, s.clip_rect, &mut out));
    out
}

/// What the conversation view shows of an answer with this text.
fn answer(text: &str) -> Vec<(String, Rect)> {
    let ctx = egui::Context::default();
    let mut app = App::offline(&ctx);
    let id = Uuid::new_v4();
    seed(&mut app, HostKey::Local, id, Tool::Claude, text);
    app.ui.set_conversation((HostKey::Local, id), true);
    frame(&ctx, &mut app, HostKey::Local, id, vec![]);
    texts(&frame(&ctx, &mut app, HostKey::Local, id, vec![]))
}

fn at(shown: &[(String, Rect)], text: &str) -> Rect {
    shown.iter().find(|(t, _)| t == text).unwrap_or_else(|| panic!("{text:?} is shown: {shown:?}")).1
}

#[test]
fn a_table_is_drawn_in_columns_inside_the_panel() {
    let shown = answer(
        "할 수 있어요.\n\n| 분야 | 할 수 있는 일 |\n|---|---|\n| **프로젝트** | 목록 보기, 폴더 등록, 이름 변경, 즐겨찾기, 보관, 그리고 한 줄에 다 들어가지 않을 만큼 긴 설명 |\n| 노트 | `쓰기` |\n\n끝",
    );
    assert!(!shown.iter().any(|(t, _)| t.contains('|') || t.contains("---") || t.contains("**")), "{shown:?}");
    let (head, value) = (at(&shown, "분야"), at(&shown, "할 수 있는 일"));
    let (name, note, write) = (at(&shown, "프로젝트"), at(&shown, "노트"), at(&shown, "쓰기"));
    let long = shown.iter().find(|(t, _)| t.starts_with("목록 보기")).expect("the long cell").1;
    assert!((head.center().y - value.center().y).abs() < 4.0, "one row: {head} {value}");
    for (left, right) in [(head, value), (name, long), (note, write)] {
        assert!(left.right() < right.left(), "columns stay apart: {left} {right}");
    }
    assert!((value.left() - long.left()).abs() < 4.0 && (long.left() - write.left()).abs() < 4.0, "one column");
    assert!(long.height() > name.height() * 1.8, "a long cell wraps");
    assert!(long.right() <= 390.0, "{long}");
    assert!(head.bottom() < name.top() && long.bottom() < note.top() && note.bottom() < at(&shown, "끝").top());
}

#[test]
fn code_quotes_and_task_lists_keep_their_text_and_shape() {
    let code = "fn main() {\n    let a = 1 | 2;\n}";
    let shown =
        answer(&format!("앞\n\n```rust\n{code}\n```\n\n> 인용한 글\n\n- [x] 끝난 일\n- [ ] 남은 일\n- 그냥 항목"));
    let (before, code, quote) = (at(&shown, "앞"), at(&shown, code), at(&shown, "인용한 글"));
    assert!(before.left() < code.left() && before.left() < quote.left(), "set in: {before} {code} {quote}");
    for text in ["끝난 일", "남은 일", "그냥 항목"] {
        at(&shown, text);
    }
    let marker = |text: &str| {
        let item = at(&shown, text);
        shown
            .iter()
            .find(|(t, r)| t != text && (r.center().y - item.center().y).abs() < 6.0 && r.right() < item.left())
            .unwrap_or_else(|| panic!("a marker before {text}: {shown:?}"))
            .0
            .clone()
    };
    let marks = [marker("끝난 일"), marker("남은 일"), marker("그냥 항목")];
    assert!(marks[0] != marks[1] && marks[1] != marks[2] && marks[2] == "•", "{marks:?}");
}

#[test]
fn a_wrapped_list_item_keeps_its_indent_and_ranges_keep_their_tildes() {
    let long = "첫 항목은 좁은 화면에서 여러 줄로 접힐 만큼 길게 써서 둘째 줄이 어디서 시작하는지 볼 수 있게 해요";
    let shown = answer(&format!("1. {long}\n2. 둘째\n   - 안쪽\n\n12~13일과 14~15일, ~~취소한 말~~"));
    let (first, second, inner) = (at(&shown, long), at(&shown, "둘째"), at(&shown, "안쪽"));
    assert!(first.height() > second.height() * 1.8);
    assert!(at(&shown, "1.").right() < first.left(), "the number stands before every line");
    assert!((first.left() - second.left()).abs() < 4.0 && second.left() + 8.0 < inner.left());
    at(&shown, "12~13일과 14~15일, 취소한 말");
}

#[test]
fn the_whole_of_a_cut_answer_keeps_its_formatting() {
    let ctx = egui::Context::default();
    let mut app = App::offline(&ctx);
    let (host, id) = (HostKey::Local, Uuid::new_v4());
    seed(&mut app, host, id, Tool::Claude, "");
    let message = ConversationMessage {
        seq: 1,
        id: Uuid::new_v4(),
        role: Role::Assistant,
        text: "앞부분".into(),
        truncated: true,
        at: None,
    };
    app.hub.seed::<RecordsMessageTextPage>(
        host,
        &MessageTextQuery { session_id: id, id: message.id, offset: 0 },
        MessageTextPage { text: "| 가 | 나 |\n|---|---|\n| 1 | 2 |".into(), next_offset: None },
    );
    app.hub.seed::<RecordsConversationPage>(
        host,
        &ConversationQuery { session_id: id, before: None, until: None },
        ConversationPage { has_older: false, next_at: None, messages: vec![message] },
    );
    app.ui.set_conversation((host, id), true);
    frame(&ctx, &mut app, host, id, vec![]);
    let cut = frame(&ctx, &mut app, host, id, vec![]);
    let whole = texts(&click(&ctx, &mut app, host, id, label(&cut, "메시지 전문 읽기").unwrap()));
    assert!((at(&whole, "가").center().y - at(&whole, "나").center().y).abs() < 4.0, "{whole:?}");
    assert!(!whole.iter().any(|(t, _)| t.contains('|')), "{whole:?}");
}

#[test]
fn a_view_shows_how_the_session_runs() {
    use PaneFace::*;
    let (chat, terminal) = (Some(Mode::Chat), Some(Mode::Terminal));
    for running in [true, false] {
        assert_eq!(pane_face(true, running, chat), Chat);
        assert_eq!(pane_face(true, running, None), DialogueOverTerminal);
        assert_eq!(pane_face(false, running, terminal), Terminal);
        assert_eq!(pane_face(false, running, None), Terminal);
    }
    assert_eq!(pane_face(true, false, terminal), Chat, "it starts with the next message");
    assert_eq!(pane_face(true, true, terminal), DialogueOverTerminal);
    assert_eq!(pane_face(false, true, chat), TerminalOverChat);
    assert_eq!(pane_face(false, false, chat), Terminal);
}

/// A running session, which waits for an answer (`asks`) or gives one (`busy`).
pub(crate) fn run(app: &mut App, tool: Tool, parent: Option<Uuid>, asks: bool, busy: bool) -> Uuid {
    let id = Uuid::new_v4();
    let host = HostKey::Local;
    seed(app, host, id, tool, "saved");
    let mut info = (*app.hub.query::<SessionsGet>(host, &ById { id }).data.unwrap()).clone();
    info.session.parent_id = parent;
    let attention = asks.then(|| serde_json::json!({"kind": "approval", "text": "?", "since": "2026-01-01T00:00:00Z"}));
    info.live = serde_json::from_value(serde_json::json!({
        "id": id, "phase": "running", "busy": busy, "attention": attention, "last_output_at": null, "cols": 80,
        "rows": 24, "pid": 1, "input_owner": null, "unread": false
    }))
    .unwrap();
    app.hub.seed::<SessionsGet>(host, &ById { id }, info);
    id
}

fn changing(app: &App, ids: &[Uuid]) -> Vec<bool> {
    ids.iter().map(|id| chat::changing(app, *id)).collect()
}

const HOST: HostKey = HostKey::Local;

#[test]
fn a_press_on_a_view_changes_the_run_and_the_default_does_not() {
    use crate::views::assistant::chat::tests::open;
    use runwick_core::api::chat::Turn;
    let ctx = egui::Context::default();
    let mut app = App::offline(&ctx);
    let ids: Vec<Uuid> = (0..3).map(|_| run(&mut app, Tool::Claude, None, false, false)).collect();
    ids.iter().for_each(|id| open(&mut app, *id, Mode::Terminal, true, Turn::Idle, vec![]));
    let output = frame(&ctx, &mut app, HOST, ids[0], vec![]);
    let output = click(&ctx, &mut app, HOST, ids[0], label(&output, "대화").unwrap());
    assert_eq!(changing(&app, &ids), [true, false, false]);
    click(&ctx, &mut app, HOST, ids[0], label(&output, "모든 세션에 적용").unwrap());
    for id in &ids[1..] {
        let output = frame(&ctx, &mut app, HOST, *id, vec![]);
        assert!(label(&output, "saved").is_some() && label(&output, "터미널로 실행 중이에요").is_some());
        assert!(label(&output, "CLI 입력").is_none());
    }
    assert_eq!(changing(&app, &ids), [true, false, false]);
    let output = frame(&ctx, &mut app, HOST, ids[1], vec![]);
    click(&ctx, &mut app, HOST, ids[1], label(&output, "채팅으로 바꾸기").unwrap());
    assert_eq!(changing(&app, &ids), [true, true, false]);
}

#[test]
fn the_bar_cuts_off_no_answer_and_no_question() {
    use crate::views::assistant::chat::tests::open;
    use runwick_core::api::chat::Turn;
    for (mode, words, back) in [
        (Mode::Terminal, ["터미널로 실행 중이에요 · 답이 끝나면 바꿀 수 있어요", "채팅으로 바꾸기"], "터미널 보기"),
        (Mode::Chat, ["채팅으로 실행 중이에요 · 답이 끝나면 바꿀 수 있어요", "터미널로 바꾸기"], "대화 보기"),
    ] {
        let ctx = egui::Context::default();
        let mut app = App::offline(&ctx);
        app.ui.conversation_default = mode == Mode::Terminal;
        let busy = run(&mut app, Tool::Codex, None, false, true);
        let asks = run(&mut app, Tool::Codex, None, true, true);
        [busy, asks].iter().for_each(|id| open(&mut app, *id, mode, true, Turn::Idle, vec![]));
        let output = frame(&ctx, &mut app, HOST, busy, vec![]);
        assert!(label(&output, words[0]).is_some());
        click(&ctx, &mut app, HOST, busy, label(&output, words[1]).unwrap());
        let output = frame(&ctx, &mut app, HOST, asks, vec![]);
        click(&ctx, &mut app, HOST, asks, label(&output, back).unwrap());
        assert_eq!(changing(&app, &[busy, asks]), [false, false]);
        assert_eq!(app.ui.shows_conversation((HOST, asks)), mode == Mode::Chat);
    }
}

#[test]
fn workers_and_devices_keep_the_strip_of_the_terminal() {
    let ctx = egui::Context::default();
    let mut app = App::offline(&ctx);
    app.ui.conversation_default = true;
    let worker = run(&mut app, Tool::Claude, Some(Uuid::new_v4()), false, false);
    assert!(label(&frame(&ctx, &mut app, HOST, worker, vec![]), "CLI 입력").is_some());
    let device = HostKey::Device(Uuid::new_v4());
    let id = Uuid::new_v4();
    seed(&mut app, device, id, Tool::Claude, "saved");
    assert!(label(&frame(&ctx, &mut app, device, id, vec![]), "세션 상태").is_some());
}

#[test]
fn new_sessions_follow_the_usual_view() {
    let mut app = App::offline(&egui::Context::default());
    let device = HostKey::Device(Uuid::new_v4());
    assert!(!chat::for_new(&app, HOST, Tool::Claude));
    app.ui.conversation_default = true;
    assert!(chat::for_new(&app, HOST, Tool::Claude) && chat::for_new(&app, HOST, Tool::Codex));
    assert!(!chat::for_new(&app, HOST, Tool::Shell) && !chat::for_new(&app, device, Tool::Claude));
}

#[test]
fn the_keyboard_goes_to_the_chat_that_was_asked_for() {
    use crate::views::assistant::chat::tests::{draft, open};
    use runwick_core::api::chat::Turn;
    let ctx = egui::Context::default();
    let mut app = App::offline(&ctx);
    app.ui.conversation_default = true;
    let ids = [0, 1].map(|_| run(&mut app, Tool::Claude, None, false, false));
    ids.iter().for_each(|id| open(&mut app, *id, Mode::Chat, true, Turn::Idle, vec![]));
    let both = |app: &mut App, events: Vec<Event>| {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 440.0))),
            events,
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            let (left, right) = ui.max_rect().split_left_right_at_fraction(0.5);
            for (id, rect) in ids.iter().zip([left, right]) {
                ui.scope_builder(UiBuilder::new().max_rect(rect).id_salt(id), |ui| show(app, ui, HOST, *id, true));
            }
        });
        output.textures_delta.clear();
        output
    };
    let output = both(&mut app, vec![]);
    assert!(label(&output, "Claude Code에게 메시지 보내기").is_some());
    assert!(label(&output, "하던 작업을 찾아줘").is_none(), "that is for the assistant");
    let ws = WsKey { host: HOST, id: uuid::Uuid::nil() };
    app.ui.selected_ws = Some(ws);
    for (n, word) in [(1, "둘"), (0, "하나")] {
        app.ui.open_tab(ws, TabKind::Terminal { host: HOST, session: ids[n] });
        crate::terminal::focus(&mut app, HOST, ids[n]);
        both(&mut app, vec![]);
        both(&mut app, vec![Event::Text(word.into())]);
        assert_eq!(draft(&app, ids[n]), word);
    }
    assert_eq!(draft(&app, ids[1]), "둘");
}

/// Two questions on screen: reading and answering one leaves the other as it was.
#[test]
fn two_chats_keep_their_questions_apart() {
    use crate::views::assistant::chat::tests::{open, permission};
    use runwick_core::api::chat::Turn;
    let ctx = egui::Context::default();
    let mut app = App::offline(&ctx);
    app.ui.conversation_default = true;
    let ids = [0, 1].map(|_| run(&mut app, Tool::Claude, None, true, true));
    for (n, id) in ids.iter().enumerate() {
        open(&mut app, *id, Mode::Chat, true, Turn::Working, vec![permission(n as u128 + 1)]);
    }
    let mut time = 0.0;
    let mut both = |app: &mut App, events: Vec<Event>| {
        time += 0.2;
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(900.0, 700.0))),
            time: Some(time),
            focused: true,
            events,
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            let (left, right) = ui.max_rect().split_left_right_at_fraction(0.5);
            for (id, rect) in ids.iter().zip([left, right]) {
                ui.scope_builder(UiBuilder::new().max_rect(rect).id_salt(id), |ui| show(app, ui, HOST, *id, true));
            }
        });
        output.textures_delta.clear();
        output
    };
    let mut output = both(&mut app, vec![]);
    for _ in 0..15 {
        output = both(&mut app, vec![]);
    }
    app.hub.pump();
    let button = texts(&output).into_iter().filter(|(t, _)| t == "허용").map(|(_, r)| r.center()).next().unwrap();
    for pressed in [true, false] {
        let modifiers = Default::default();
        let event = Event::PointerButton { pos: button, button: PointerButton::Primary, pressed, modifiers };
        both(&mut app, vec![Event::PointerMoved(button), event]);
    }
    both(&mut app, vec![]);
    assert_eq!(app.hub.pump().1.len(), 1, "one answer, although the other chat is drawn after it");
}

/// The bar says that it waits and leads there; a refusal over it would cover its button.
#[test]
fn a_press_on_the_dialogue_leaves_a_question_in_the_terminal() {
    use crate::views::assistant::chat::tests::open;
    use runwick_core::api::chat::Turn;
    let ctx = egui::Context::default();
    let mut app = App::offline(&ctx);
    let id = run(&mut app, Tool::Claude, None, true, false);
    open(&mut app, id, Mode::Terminal, true, Turn::Idle, vec![]);
    let output = frame(&ctx, &mut app, HOST, id, vec![]);
    let output = click(&ctx, &mut app, HOST, id, label(&output, "대화").unwrap());
    assert_eq!(changing(&app, &[id]), [false]);
    assert!(label(&output, "터미널에서 확인을 기다리고 있어요").is_some());
    click(&ctx, &mut app, HOST, id, label(&output, "터미널 보기").unwrap());
    assert!(!app.ui.shows_conversation((HOST, id)));
}
