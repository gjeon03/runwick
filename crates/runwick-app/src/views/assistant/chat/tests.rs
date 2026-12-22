use super::*;
use crate::views::assistant::cards::tests::card;
use crate::views::assistant::tests::{conversation, seed};
use egui::{Event, Key, Modifiers, PointerButton};
use runwick_core::api::assistant::{AssistantCards, CardKind};
use runwick_core::api::projects::ById;
use runwick_core::api::records::{
    ConversationMessage, ConversationPage, ConversationQuery, RecordsConversationPage, Role,
};
use runwick_core::api::sessions::Tool;
use uuid::Uuid;

const SIZE: Vec2 = Vec2::new(560.0, 800.0);

/// The host is from before there was a chat: the tab shows what is saved.
pub(crate) fn before_chat(app: &mut App) {
    app.feat.assistant.chat.old_host = true;
}

/// A session whose chat the window has read.
pub(crate) fn open(app: &mut App, session_id: SessionId, mode: Mode, running: bool, turn: Turn, bodies: Vec<Body>) {
    let items: Vec<ChatItem> = bodies.into_iter().zip(1..).map(|(body, id)| item(id, body)).collect();
    let (since, epoch) = (Some(minutes_ago(100)), Uuid::from_u128(1));
    let view = ChatView { session_id, mode, running, turn, epoch, rev: 1, since, items };
    app.feat.assistant.chat.chats.insert(session_id, Chat { view: Some(view), ..Chat::default() });
}

/// A chat that had the keyboard when its tab was left.
pub(crate) fn left_behind(app: &mut App, session: SessionId) {
    open(app, session, Mode::Chat, true, Turn::Idle, vec![]);
    let chat = app.feat.assistant.chat.chats.get_mut(&session).unwrap();
    (chat.place, chat.focused, chat.drawn) = (Place::Session, true, Some(0));
}

pub(crate) fn draft(app: &App, session: SessionId) -> &str {
    &app.feat.assistant.chat.chats[&session].draft
}

/// A question for permission that waits.
pub(crate) fn permission(id: u128) -> Body {
    Body::Ask(Ask { id: Uuid::from_u128(id), ..ask(Vec::new()) })
}

fn minutes_ago(minutes: i64) -> runwick_core::Ts {
    runwick_core::now() - chrono::Duration::minutes(minutes)
}

fn item(id: u64, body: Body) -> ChatItem {
    ChatItem { id, at: minutes_ago(100 - id as i64), body }
}

fn sent(text: &str) -> Body {
    Body::Sent { text: text.into(), by_runwick: false, images: 0 }
}

fn answer(text: &str) -> Body {
    Body::Answer { text: text.into() }
}

fn step(title: &str, output: &str, state: StepState) -> Body {
    Body::Step { title: title.into(), detail: format!("detail of {title}"), output: output.into(), state }
}

fn ask(questions: Vec<Question>) -> Ask {
    Ask {
        id: Uuid::from_u128(7),
        title: "명령 실행 · 지우기".into(),
        text: "rm -r build".into(),
        reason: None,
        always: None,
        questions,
        end: None,
        chosen: Vec::new(),
    }
}

/// The assistant's tab with one conversation that runs as a chat.
struct Tab {
    ctx: egui::Context,
    app: App,
    conv: SessionInfo,
    time: f64,
}

impl Tab {
    fn new(turn: Turn, bodies: Vec<Body>) -> Self {
        let ctx = egui::Context::default();
        let mut app = App::offline(&ctx);
        let conv = conversation(Tool::Claude, 200, None);
        seed(&mut app, vec![conv.clone()]);
        let items: Vec<ChatItem> = bodies.into_iter().zip(1..).map(|(body, id)| item(id, body)).collect();
        let since = Some(minutes_ago(100));
        let session_id = conv.session.id;
        let epoch = Uuid::from_u128(1);
        let view = ChatView { session_id, mode: Mode::Chat, running: true, turn, epoch, rev: 1, since, items };
        app.feat.assistant.chat.chats.insert(session_id, Chat { view: Some(view), ..Chat::default() });
        let mut tab = Self { ctx, app, conv, time: 0.0 };
        tab.saved(Vec::new(), false);
        tab.cards(Vec::new());
        tab
    }

    /// What the records have from before the items.
    fn saved(&mut self, messages: Vec<ConversationMessage>, has_older: bool) {
        let until = self.chat().view.as_ref().and_then(|v| v.since);
        let query = ConversationQuery { session_id: self.conv.session.id, before: None, until };
        let page = ConversationPage { messages, has_older, next_at: None };
        self.app.hub.seed::<RecordsConversationPage>(HostKey::Local, &query, page);
    }

    fn cards(&mut self, cards: Vec<Card>) {
        self.app.hub.seed::<AssistantCards>(HostKey::Local, &ById { id: self.conv.session.id }, cards);
    }

    fn chat(&mut self) -> &mut Chat {
        self.app.feat.assistant.chat.chats.get_mut(&self.conv.session.id).unwrap()
    }

    fn frame(&mut self, events: Vec<Event>) -> egui::FullOutput {
        self.time += 0.1;
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, SIZE)),
            time: Some(self.time),
            focused: true,
            events,
            ..Default::default()
        };
        let app = &mut self.app;
        let mut output = self.ctx.run_ui(input, |ui| {
            egui::CentralPanel::default().show(ui, |ui| crate::views::assistant::show(app, ui));
        });
        output.textures_delta.clear();
        output
    }

    /// The tab once everything has its place.
    fn settled(&mut self) -> egui::FullOutput {
        (0..12).for_each(|_| _ = self.frame(Vec::new()));
        self.frame(Vec::new())
    }

    fn press(&mut self, at: Pos2) {
        let button = |pressed| Event::PointerButton {
            pos: at,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        self.frame(vec![Event::PointerMoved(at), button(true)]);
        self.frame(vec![button(false)]);
    }

    fn key(&mut self, key: Key, modifiers: Modifiers) {
        let event = |pressed| Event::Key { key, physical_key: None, pressed, repeat: false, modifiers };
        self.frame(vec![event(true)]);
        self.frame(vec![event(false)]);
    }

    fn write(&mut self, text: &str) {
        self.app.feat.assistant.focus = true;
        self.frame(Vec::new());
        self.frame(vec![Event::Text(text.into())]);
    }

    /// Carry out what the host answered; offline every call fails.
    fn pump(&mut self) -> usize {
        let tasks = self.app.hub.pump().1;
        let n = tasks.len();
        tasks.into_iter().for_each(|task| task(&mut self.app));
        n
    }

    fn event(&mut self, delta: Option<Delta>) {
        let event = ChatEvent { session_id: self.conv.session.id, delta };
        on_event(&mut self.app, HostKey::Local, EVENT_CHAT, &serde_json::to_value(event).unwrap());
    }

    fn delta(&mut self, items: Vec<ChatItem>, grown: Vec<Grown>) -> Delta {
        let v = self.chat().view.as_ref().unwrap();
        let (base, turn, running) = (v.rev, v.turn, v.running);
        Delta { epoch: v.epoch, base, rev: base + 1, running, turn, since: v.since.unwrap(), first: 0, items, grown }
    }
}

/// Every text on screen, with its place; not what is clipped away.
fn texts(output: &egui::FullOutput) -> Vec<(String, Rect)> {
    fn walk(shape: &egui::Shape, clip: Rect, out: &mut Vec<(String, Rect)>) {
        match shape {
            egui::Shape::Text(t) => {
                let rect = Rect::from_min_size(t.pos, t.galley.size());
                if clip.intersects(rect) {
                    out.push((t.galley.text().to_string(), rect));
                }
            }
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, clip, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    output.shapes.iter().for_each(|s| walk(&s.shape, s.clip_rect, &mut out));
    out
}

fn find(output: &egui::FullOutput, text: &str) -> Option<Rect> {
    texts(output).into_iter().find(|(t, _)| t == text).map(|(_, rect)| rect)
}

fn at(output: &egui::FullOutput, text: &str) -> Rect {
    find(output, text).unwrap_or_else(|| panic!("{text:?} is on screen: {:?}", texts(output)))
}

#[test]
fn the_conversation_reads_like_one() {
    let steps = [step("파일 읽기", "one", StepState::Done), step("명령 실행", "two", StepState::Done)];
    let [first, second] = steps;
    let bodies = vec![sent("해 줘"), answer("볼게요"), first, second, answer("다 했어요")];
    let mut tab = Tab::new(Turn::Idle, bodies);
    let output = tab.settled();
    let (mine, before, last) = (at(&output, "해 줘"), at(&output, "볼게요"), at(&output, "다 했어요"));
    assert!(mine.left() > SIZE.x / 2.0 && before.left() < 60.0, "mine at the right, the answer at the left");
    let fold = at(&output, "작업 2개 · 명령 실행");
    assert!(mine.bottom() < before.top() && before.bottom() < fold.top() && fold.bottom() < last.top());
    assert!(find(&output, "detail of 파일 읽기").is_none(), "what was done is folded");

    tab.press(fold.center());
    let output = tab.settled();
    for text in ["detail of 파일 읽기", "one", "detail of 명령 실행", "two"] {
        at(&output, text);
    }
    tab.press(at(&output, "작업 2개 · 명령 실행").center());
    assert!(find(&tab.settled(), "detail of 파일 읽기").is_none(), "pressed again, it is folded");
}

#[test]
fn steps_that_asked_first_stay_in_one_line() {
    let asked = |title: &str, end| Body::Ask(Ask { title: title.into(), end: Some(end), ..ask(Vec::new()) });
    let bodies = vec![
        sent("해 줘"),
        step("하나", "", StepState::Done),
        asked("하나", AskEnd::Allowed),
        step("둘", "", StepState::Failed),
        asked("둘", AskEnd::Denied),
        answer("여기까지"),
        step("셋", "", StepState::Done),
        asked("셋", AskEnd::Allowed),
    ];
    let mut tab = Tab::new(Turn::Idle, bodies);
    let output = tab.settled();
    at(&output, "거절 1개");
    at(&output, "허용함");
    tab.press(at(&output, "작업 2개 · 둘").center());
    let output = tab.settled();
    at(&output, "하나 · 허용함");
    at(&output, "둘 · 거절함");
}

#[test]
fn an_answer_grows_as_it_is_written() {
    let mut tab = Tab::new(Turn::Working, vec![sent("?")]);
    at(&tab.settled(), "생각하는 중…");
    let delta = tab.delta(vec![item(2, answer("안녕"))], Vec::new());
    tab.event(Some(delta));
    let delta = tab.delta(Vec::new(), vec![Grown { id: 2, from: 6, text: "하세요".into() }]);
    tab.event(Some(delta));
    let output = tab.settled();
    at(&output, "안녕하세요");
    assert!(find(&output, "생각하는 중…").is_none(), "the answer itself shows that it is being written");

    // A change after one that was missed: the conversation is read again, and shown meanwhile.
    tab.pump();
    let mut delta = tab.delta(vec![item(3, answer("셋째"))], Vec::new());
    (delta.base, delta.rev) = (delta.base + 1, delta.rev + 1);
    tab.event(Some(delta));
    assert!(tab.chat().stale);
    at(&tab.frame(Vec::new()), "안녕하세요");
    assert!(tab.chat().reading);
}

#[test]
fn changes_that_come_while_the_conversation_is_read_are_not_lost() {
    let mut tab = Tab::new(Turn::Working, vec![answer("하나")]);
    let older = tab.chat().view.clone().unwrap();
    let next = tab.delta(vec![item(2, answer("둘"))], Vec::new());
    let chat = tab.chat();
    (chat.view, chat.reading) = (None, true);
    tab.event(Some(next));
    tab.chat().read(Ok(older.clone()));
    let chat = tab.chat();
    assert_eq!(chat.view.as_ref().unwrap().items.len(), 2);
    assert!(!chat.stale && !chat.reading);
    // An answer of the host that is older than what the window knows takes nothing back.
    chat.read(Ok(older));
    assert_eq!(chat.view.as_ref().unwrap().items.len(), 2);
}

#[test]
fn enter_sends_and_shift_enter_starts_a_line() {
    let mut tab = Tab::new(Turn::Idle, vec![answer("네")]);
    tab.settled();
    tab.pump();
    tab.write("첫 줄");
    tab.key(Key::Enter, Modifiers::SHIFT);
    tab.frame(vec![Event::Text("둘째 줄".into())]);
    assert_eq!(tab.chat().draft, "첫 줄\n둘째 줄");
    assert!(tab.chat().sending.is_none());
    tab.key(Key::Enter, Modifiers::NONE);
    assert_eq!(tab.chat().draft, "");
    let output = tab.settled();
    at(&output, "첫 줄\n둘째 줄");
    at(&output, "보내는 중…");

    // The host did not take it: the text is the person's, so it comes back.
    tab.write("그 사이에 쓴 글");
    tab.pump();
    assert!(tab.chat().sending.is_none());
    assert_eq!(tab.chat().draft, "첫 줄\n둘째 줄\n그 사이에 쓴 글");
}

#[test]
fn a_message_is_shown_once_while_it_is_on_its_way() {
    let mut tab = Tab::new(Turn::Idle, vec![sent("또"), answer("네")]);
    tab.settled();
    tab.write("또");
    tab.key(Key::Enter, Modifiers::NONE);
    let count = |output: &egui::FullOutput| texts(output).iter().filter(|(t, _)| t == "또").count();
    assert_eq!(count(&tab.settled()), 2, "the one said before and the new one");
    let delta = tab.delta(vec![item(3, sent("또"))], Vec::new());
    tab.event(Some(delta));
    assert!(tab.chat().sending.is_none());
    assert_eq!(count(&tab.settled()), 2);
}

#[test]
fn while_the_ai_answers_the_button_stops_it_and_the_text_stays() {
    let mut tab = Tab::new(Turn::Working, vec![sent("?"), answer("음")]);
    tab.settled();
    tab.pump();
    tab.write("다음 말");
    tab.key(Key::Enter, Modifiers::NONE);
    assert_eq!(tab.chat().draft, "다음 말", "nothing is sent and nothing is lost");
    assert!(tab.chat().sending.is_none());
    let output = tab.settled();
    at(&output, "답이 끝나면 보낼 수 있어요");
    assert_eq!(tab.pump(), 0);
    let button = Pos2::new(SIZE.x - 48.0, SIZE.y - 48.0);
    tab.press(button);
    assert_eq!(tab.pump(), 1, "it asked the host to stop the answer");
}

#[test]
fn a_permission_is_asked_above_the_box_and_answered_once_it_was_read() {
    let asks = Ask { always: Some("Bash(rm *)".into()), ..ask(Vec::new()) };
    let mut tab = Tab::new(Turn::Working, vec![sent("지워 줘"), Body::Ask(asks.clone())]);
    let first = tab.frame(Vec::new());
    let allow = |output: &egui::FullOutput| at(output, "허용").center();
    tab.press(allow(&first));
    tab.pump();
    assert!(tab.chat().asks().is_some());
    let output = tab.settled();
    let text = texts(&output).into_iter().find(|(t, _)| t.starts_with("rm -r build")).expect("all of it");
    assert!(text.0.contains("Bash(rm *)"), "what [다시 묻지 않기] would allow is said");
    let write = at(&output, "비서에게 부탁하기");
    assert!(text.1.bottom() < write.top() && at(&output, "다시 묻지 않기").bottom() < write.top());
    at(&output, "위 질문에 답하면 이어서 해요");
    tab.press(allow(&output));
    assert_eq!(tab.pump(), 1, "the answer goes to the host");

    let ended = item(2, Body::Ask(Ask { end: Some(AskEnd::Allowed), ..asks }));
    let delta = tab.delta(vec![ended], Vec::new());
    tab.event(Some(delta));
    let output = tab.settled();
    at(&output, "허용했어요 · 명령 실행 · 지우기");
    assert!(find(&output, "허용").is_none());

    // The box to write in has the keyboard again without a click into it.
    tab.frame(vec![Event::Text("그리고".into())]);
    assert_eq!(tab.chat().draft, "그리고");
    tab.key(Key::Escape, Modifiers::NONE);
    tab.settled();
    tab.frame(vec![Event::Text("x".into())]);
    assert_eq!(tab.chat().draft, "그리고", "Escape leaves the box");
}

#[test]
fn a_question_with_choices_is_answered_with_buttons() {
    let choice = |label: &str| Choice { label: label.into(), description: format!("{label} 설명") };
    let choices = vec![choice("빨강"), choice("파랑")];
    let question = Question { text: "무슨 색?".into(), choices, multiple: false, secret: false };
    let mut tab = Tab::new(Turn::Working, vec![sent("칠해 줘"), Body::Ask(ask(vec![question]))]);
    let output = tab.settled();
    tab.pump();
    at(&output, "무슨 색?");
    tab.press(at(&output, "보내기").center());
    assert_eq!(tab.pump(), 0, "nothing is picked yet");
    tab.press(at(&output, "파랑").center());
    let output = tab.settled();
    tab.press(at(&output, "보내기").center());
    assert_eq!(tab.pump(), 1);
}

#[test]
fn cards_stand_below_the_answer_and_the_ones_that_wait_above_the_box() {
    let bodies = vec![sent("시작해"), answer("시작했어요"), sent("멈춰"), answer("허용해 주세요")];
    let mut tab = Tab::new(Turn::Idle, bodies);
    let made =
        |kind, status, summary, minutes| Card { created_at: minutes_ago(minutes), ..card(kind, status, summary) };
    tab.cards(vec![
        made(CardKind::SessionStop, CardStatus::Waiting, "멈출까요", 96),
        made(CardKind::SessionStart, CardStatus::Done, "세션 시작함", 98),
    ]);
    let output = tab.settled();
    let (done, next) = (at(&output, "세션 시작함"), at(&output, "멈춰"));
    assert!(at(&output, "시작했어요").bottom() < done.top() && done.bottom() < next.top());
    let waits = at(&output, "멈출까요");
    assert!(at(&output, "허용해 주세요").bottom() < waits.top());
    assert!(waits.bottom() < at(&output, "비서에게 부탁하기").top());
}

fn message(seq: i64, role: Role, text: String) -> ConversationMessage {
    ConversationMessage {
        id: Uuid::from_u128(1000 + seq as u128),
        seq,
        role,
        text,
        truncated: false,
        at: Some(minutes_ago(2000 - seq)),
    }
}

#[test]
fn older_messages_come_in_above_without_moving_what_is_read() {
    let mut tab = Tab::new(Turn::Idle, vec![sent("지금"), answer("마지막 답")]);
    let page =
        |from: i64| (from..from + 30).map(|n| message(n, Role::Assistant, format!("답 {n}"))).collect::<Vec<_>>();
    tab.saved(page(100), true);
    let output = tab.settled();
    let end = at(&output, "마지막 답");
    assert!(end.bottom() < at(&output, "비서에게 부탁하기").top(), "the end is in sight");
    assert!(find(&output, "답 100").is_none());

    // Up to the top.
    let wheel = |y| Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: Vec2::new(0.0, y),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Unknown,
        modifiers: Modifiers::NONE,
    };
    for _ in 0..60 {
        tab.frame(vec![Event::PointerMoved(Pos2::new(280.0, 300.0)), wheel(200.0)]);
    }
    let output = tab.settled();
    let before = at(&output, "답 101").top();
    at(&output, "이전 대화를 불러오는 중…");
    tab.chat().past.push_older(ConversationPage { messages: page(70), has_older: false, next_at: None });
    let output = tab.frame(Vec::new());
    assert!((at(&output, "답 101").top() - before).abs() < 1.5, "what is read stays where it is");
    let output = tab.settled();
    assert!((at(&output, "답 101").top() - before).abs() < 1.5);

    // A new message goes to the end.
    tab.write("새 말");
    tab.key(Key::Enter, Modifiers::NONE);
    at(&tab.settled(), "새 말");
}

#[test]
fn the_conversation_moves_exactly_as_far_as_it_is_scrolled() {
    let bodies = (0..60).map(|n| match n % 4 {
        0 => sent(&format!("말 {n}")),
        1 => answer(&format!("글 {n}\n\n| 표 {n} | 값 |\n|---|---|\n| 칸 {n} | {} |", "긴 값 ".repeat(40))),
        2 => step(&format!("일 {n}"), "", StepState::Done),
        _ => answer(&format!("답 {n}\n\n```\n코드 {n}\n```\n\n{}", "길게 이어지는 글 ".repeat(60))),
    });
    let mut tab = Tab::new(Turn::Idle, bodies.collect());
    let numbered = |output: &egui::FullOutput| {
        let ours = |t: &str| ["말 ", "글 ", "표 ", "칸 ", "일 ", "답 ", "코드 "].iter().any(|p| t.starts_with(p));
        texts(output).into_iter().filter(|(t, _)| ours(t)).map(|(t, r)| (t, r.top())).collect::<HashMap<_, _>>()
    };
    let wheel = |phase, y| Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: Vec2::new(0.0, y),
        phase,
        source: egui::MouseWheelSource::Trackpad,
        modifiers: Modifiers::NONE,
    };
    tab.settled();
    tab.frame(vec![Event::PointerMoved(Pos2::new(280.0, 300.0)), wheel(egui::TouchPhase::Start, 0.0)]);
    for (push, edge) in [(37.0, "말 0"), (-37.0, "답 59")] {
        // What is scrolled shows in the next frame.
        let mut was = numbered(&tab.frame(vec![wheel(egui::TouchPhase::Move, push)]));
        let (mut moved, mut stopped) = (0, false);
        for _ in 0..600 {
            let now = numbered(&tab.frame(vec![wheel(egui::TouchPhase::Move, push)]));
            let steps: Vec<f32> = now.iter().filter_map(|(t, y)| Some(y - was.get(t)?)).collect();
            let first = *steps.first().expect("something stays in sight");
            assert!(steps.iter().all(|s| (s - first).abs() < 1.5), "{push}: the messages moved apart: {steps:?}");
            if (first - push).abs() < 1.5 {
                assert!(!stopped, "{push}: it moved on after its edge");
                moved += 1;
            } else {
                // The last piece before the edge, then nothing.
                assert!(first * push >= 0.0 && first.abs() < push.abs(), "{push}: it jumped by {first}");
                assert!(!stopped || first.abs() < 0.01, "{push}: it moved by {first} at its edge");
                stopped = true;
            }
            was = now;
        }
        assert!(moved > 50 && stopped && was.contains_key(edge), "{push}: {moved} steps, the edge: {stopped}");
    }
}

#[test]
fn a_saved_answer_that_was_stopped_says_so() {
    let mut tab = Tab::new(Turn::Idle, vec![sent("다시")]);
    let stopped = message(2, Role::User, "[Request interrupted by user for tool use]".into());
    tab.saved(vec![message(1, Role::Assistant, "하다가".into()), stopped], false);
    let output = tab.settled();
    let note = at(&output, "답을 멈췄어요");
    assert!(note.left() < 80.0, "it is no message of the person");
    assert!(!texts(&output).iter().any(|(t, _)| t.contains("interrupted")));
}

#[test]
fn how_a_conversation_is_shown() {
    let mut tab = Tab::new(Turn::Idle, Vec::new());
    let output = tab.settled();
    at(&output, "무엇을 도와드릴까요?");
    let (chat, terminal) = (at(&output, "채팅"), at(&output, "터미널"));
    assert!(chat.right() < terminal.left());
    let conv = tab.conv.clone();
    assert_eq!(face(&mut tab.app, &conv), Face::Chat);
    tab.pump();
    tab.press(terminal.center());
    assert_eq!(tab.pump(), 1, "the host is asked to run it in a terminal");

    tab.chat().view.as_mut().unwrap().mode = Mode::Terminal;
    let output = tab.settled();
    assert!(find(&output, "비서에게 부탁하기").is_none(), "the terminal has its own input");
    at(&output, "채팅");

    let synced = conversation(Tool::Claude, 5, Some("MacBook Air"));
    assert_eq!(face(&mut tab.app, &synced), Face::Saved, "a record of another computer is only read");
    before_chat(&mut tab.app);
    assert_eq!(face(&mut tab.app, &conv), Face::Saved);
    on_event(&mut tab.app, HostKey::Local, EVENT_CONN_READY, &Value::Null);
    assert_ne!(face(&mut tab.app, &conv), Face::Saved, "the host may be a new one now");
}

#[test]
fn an_idea_is_put_into_the_box_and_not_sent() {
    let mut tab = Tab::new(Turn::Idle, Vec::new());
    let output = tab.settled();
    tab.press(at(&output, "하던 작업을 찾아줘").center());
    assert_eq!(tab.chat().draft, "하던 작업을 찾아줘");
    assert!(tab.chat().sending.is_none());
}

/// Let the threads that read pictures finish, and carry out what they and the host say.
fn read_all(app: &mut App) {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        app.hub.pump().1.into_iter().for_each(|task| task(app));
        if app.feat.assistant.chat.chats.values().all(|c| c.preparing == 0) {
            return;
        }
        assert!(std::time::Instant::now() < until, "the pictures were not read");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

fn paste() -> Event {
    Event::PasteImage(std::sync::Arc::new(egui::ColorImage::filled([4, 4], egui::Color32::RED)))
}

fn last_toast(app: &App) -> Option<&str> {
    app.toasts.last().map(|t| t.text.as_str())
}

#[test]
fn an_image_alone_can_be_sent() {
    let mut tab = Tab::new(Turn::Idle, vec![answer("네")]);
    tab.settled();
    tab.pump();
    tab.frame(vec![paste()]);
    assert_eq!(tab.chat().preparing, 0, "the box does not have the keyboard");
    tab.write("");
    tab.frame(vec![paste()]);
    assert_eq!(tab.chat().preparing, 1);
    at(&tab.frame(Vec::new()), "이미지를 읽는 중…");
    tab.key(Key::Enter, Modifiers::NONE);
    assert!(tab.chat().sending.is_none(), "the message waits for its picture");
    read_all(&mut tab.app);
    assert_eq!(tab.chat().images.len(), 1);
    tab.settled();
    tab.key(Key::Enter, Modifiers::NONE);
    assert!(tab.chat().images.is_empty() && tab.chat().sending.is_some());
    at(&tab.settled(), "이미지 1장");
    let image = Body::Sent { text: String::new(), by_runwick: false, images: 1 };
    let delta = tab.delta(vec![item(2, image)], Vec::new());
    tab.event(Some(delta));
    assert!(tab.chat().sending.is_none());
    at(&tab.settled(), "이미지 1장");
}

#[test]
fn a_failed_send_gives_everything_back() {
    let mut tab = Tab::new(Turn::Idle, vec![answer("네")]);
    tab.settled();
    tab.pump();
    let ctx = tab.ctx.clone();
    tab.chat().images = vec![images::tests::attached(&ctx), images::tests::attached(&ctx)];
    tab.write("봐 줘");
    tab.key(Key::Enter, Modifiers::NONE);
    assert!(tab.chat().images.is_empty());
    tab.write("그 뒤");
    tab.chat().images = vec![images::tests::attached(&ctx)];
    tab.pump();
    let chat = tab.chat();
    assert_eq!((chat.draft.as_str(), chat.images.len()), ("봐 줘\n그 뒤", 3));
    tab.write("!");
    assert_eq!(tab.chat().draft, "봐 줘\n그 뒤!", "writing goes on at the end");
    insert(&mut tab.app, tab.conv.session.id, "노트");
    tab.write("?");
    assert_eq!(tab.chat().draft, "봐 줘\n그 뒤!\n노트?");
}

#[test]
fn too_much_at_once_is_said_before_sending() {
    let mut tab = Tab::new(Turn::Idle, vec![answer("네")]);
    tab.settled();
    tab.pump();
    let ctx = tab.ctx.clone();
    let mut large = images::tests::attached(&ctx);
    large.image.data = "A".repeat(MAX_IMAGES_TOTAL / 3 * 4 + 8);
    tab.chat().images = vec![large];
    tab.write("봐 줘");
    tab.key(Key::Enter, Modifiers::NONE);
    assert!(tab.chat().sending.is_none());
    let chat = tab.chat();
    assert_eq!((chat.draft.as_str(), chat.images.len()), ("봐 줘", 1));
    assert_eq!(last_toast(&tab.app), Some("이미지가 너무 커요. 합쳐서 11MB까지 보낼 수 있어요"));
}

#[test]
fn a_picture_is_taken_out_of_the_box() {
    let mut tab = Tab::new(Turn::Idle, vec![answer("네")]);
    let ctx = tab.ctx.clone();
    tab.chat().images = (0..20).map(|_| images::tests::attached(&ctx)).collect();
    let output = tab.settled();
    let button = at(&output, crate::icons::X);
    tab.press(button.center());
    assert_eq!(tab.chat().images.len(), 19);
}

#[test]
fn dropped_files_find_their_chat() {
    let ctx = egui::Context::default();
    let mut app = App::offline(&ctx);
    let ids = [Uuid::new_v4(), Uuid::new_v4()];
    let file = std::env::temp_dir().join(format!("runwick-drop-{}.txt", Uuid::new_v4()));
    std::fs::write(&file, "text").unwrap();
    let path = file.to_string_lossy().to_string();
    let files = || vec![file.clone()];
    for id in ids {
        open(&mut app, id, Mode::Chat, true, Turn::Idle, vec![]);
    }
    let shown = |app: &mut App, id: Uuid, focused: bool| {
        let chat = app.feat.assistant.chat.chats.get_mut(&id).unwrap();
        (chat.drawn, chat.focused) = (Some(ctx.cumulative_frame_nr()), focused);
    };
    assert!(!images::drop_files(&mut app, &ctx, files()), "no chat was drawn");
    shown(&mut app, ids[0], false);
    assert!(images::drop_files(&mut app, &ctx, files()));
    read_all(&mut app);
    assert_eq!((draft(&app, ids[0]), draft(&app, ids[1])), (path.as_str(), ""));
    shown(&mut app, ids[1], false);
    assert!(images::drop_files(&mut app, &ctx, files()));
    assert_eq!(last_toast(&app), Some("파일을 받을 채팅의 입력창을 먼저 눌러 주세요"));
    shown(&mut app, ids[1], true);
    assert!(images::drop_files(&mut app, &ctx, files()));
    read_all(&mut app);
    assert_eq!((draft(&app, ids[0]), draft(&app, ids[1])), (path.as_str(), path.as_str()));
    std::fs::remove_file(file).unwrap();
}
