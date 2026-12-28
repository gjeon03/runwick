//! Chatting with the assistant end to end: an in-process host, fake CLIs that talk in structured
//! messages, and a window that follows the events.

use runwick_core::api::assistant::*;
use runwick_core::api::chat::*;
use runwick_core::api::ctl::CtlWhere;
use runwick_core::api::projects::ById;
use runwick_core::api::records::{ConversationQuery, RecordsConversationPage};
use runwick_core::api::sessions::*;
use runwick_core::rpc::{Message, RpcError, codes};
use runwick_core::wire::Frame;
use std::time::Duration;
use tokio::sync::mpsc::UnboundedReceiver;

mod common;
use common::*;

async fn begin(t: &T, tool: Tool) -> SessionId {
    let p = StartAssistant { tool, inherit_from: None, chat: true, cols: 100, rows: 30 };
    let info = t.call::<AssistantStart>(p).await.unwrap();
    assert_eq!(info.live.as_ref().and_then(|l| l.error.clone()), None);
    info.session.id
}

async fn say(t: &T, session_id: SessionId, text: &str) -> Result<(), RpcError> {
    t.call::<ChatSend>(ChatMessage { session_id, text: text.into(), images: Vec::new() }).await
}

async fn view(t: &T, session_id: SessionId) -> ChatView {
    t.call::<ChatGet>(ChatRef { session_id }).await.unwrap()
}

async fn until(t: &T, id: SessionId, what: &str, done: impl Fn(&ChatView) -> bool) -> ChatView {
    for _ in 0..200 {
        let v = view(t, id).await;
        if done(&v) {
            return v;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{what}: {:#?}", view(t, id).await);
}

async fn live(t: &T, id: SessionId) -> SessionLive {
    t.call::<SessionsGet>(ById { id }).await.unwrap().live.unwrap()
}

async fn set(t: &T, session_id: SessionId, mode: Mode) -> Result<ChatView, RpcError> {
    t.call::<ChatMode>(SetMode { session_id, mode, cols: 100, rows: 30 }).await
}

async fn answer(t: &T, session_id: SessionId, ask: uuid::Uuid, answer: Answer) -> Result<(), RpcError> {
    t.call::<ChatAnswerAsk>(ChatAnswer { session_id, ask, answer }).await
}

fn answers(v: &ChatView) -> Vec<&str> {
    v.items
        .iter()
        .filter_map(|i| if let Body::Answer { text } = &i.body { Some(text.as_str()) } else { None })
        .collect()
}

fn notes(v: &ChatView) -> Vec<&str> {
    v.items
        .iter()
        .filter_map(|i| if let Body::Note { text, .. } = &i.body { Some(text.as_str()) } else { None })
        .collect()
}

fn open_ask(v: &ChatView) -> Option<&Ask> {
    v.items.iter().find_map(|i| if let Body::Ask(a) = &i.body { Some(a) } else { None }.filter(|a| a.end.is_none()))
}

fn idle(v: &ChatView) -> bool {
    v.turn == Turn::Idle
}

/// Apply the chat events that came to a window. Returns false when the chat has to be read again.
fn follow(frames: &mut UnboundedReceiver<Frame>, v: &mut ChatView) -> bool {
    while let Ok(frame) = frames.try_recv() {
        let Frame::Message(Message::Event { topic, data }) = frame else { continue };
        if topic != EVENT_CHAT {
            continue;
        }
        let event: ChatEvent = serde_json::from_value(data).unwrap();
        if event.session_id == v.session_id && !event.delta.is_some_and(|d| v.apply(&d)) {
            return false;
        }
    }
    true
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_window_follows_a_conversation_as_it_is_written() {
    let t = T::new();
    let (_window, mut frames) = t.window();
    let id = begin(&t, Tool::Claude).await;
    let mut seen = view(&t, id).await;
    assert_eq!((seen.mode, seen.running, seen.turn), (Mode::Chat, true, Turn::Idle));
    while frames.try_recv().is_ok() {}
    seen = view(&t, id).await;

    say(&t, id, "안녕\n두 번째 줄").await.unwrap();
    let first = until(&t, id, "an answer", |v| idle(v) && answers(v).len() == 1).await;
    assert_eq!(answers(&first), ["echo: 안녕\n두 번째 줄"]);
    let pid = live(&t, id).await.pid;
    say(&t, id, "again").await.unwrap();
    let second = until(&t, id, "a second answer", |v| idle(v) && answers(v).len() == 2).await;
    assert_eq!(live(&t, id).await.pid, pid, "one process for the conversation");
    assert!(second.since.unwrap() <= second.items[0].at);

    for _ in 0..40 {
        assert!(follow(&mut frames, &mut seen), "no event was missed");
        if seen.rev == second.rev {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(seen, second, "the events say the same as reading it");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_assistant_may_still_operate_runwick() {
    let t = T::new();
    let id = begin(&t, Tool::Claude).await;
    let pid = t.pid_of(id);
    assert!(t.call_from_pid::<CtlWhere>(pid, None, ()).await.is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_the_person_answers_a_question_and_only_once() {
    let t = T::new();
    let id = begin(&t, Tool::Claude).await;
    say(&t, id, "ask").await.unwrap();
    let v = until(&t, id, "a question", |v| open_ask(v).is_some()).await;
    let ask = open_ask(&v).unwrap().clone();
    assert_eq!(ask.text, "touch made.txt");
    let l = live(&t, id).await;
    assert_eq!(l.attention.as_ref().map(|a| a.kind), Some(AttentionKind::Approval));
    assert!(!l.busy, "it waits for the person");

    let p = ChatAnswer { session_id: id, ask: ask.id, answer: Answer::Allow };
    for session in [Some(id), None] {
        let refused = t.call_as::<ChatAnswerAsk>(session, p.clone()).await.unwrap_err();
        assert_eq!(refused.code, codes::DENIED);
    }
    assert!(t.call_from_pid::<ChatAnswerAsk>(t.pid_of(id), None, p).await.is_err(), "nor its own process");
    assert_eq!(answer(&t, id, ask.id, Answer::Choose(vec![])).await.unwrap_err().code, codes::INVALID);
    assert_eq!(answer(&t, id, ask.id, Answer::AllowAlways).await.unwrap_err().code, codes::INVALID);
    answer(&t, id, ask.id, Answer::Allow).await.unwrap();
    assert_eq!(answer(&t, id, ask.id, Answer::Allow).await.unwrap_err().code, codes::CONFLICT);
    let v = until(&t, id, "the answer", idle).await;
    assert_eq!(answers(&v), ["echo: allowed"]);
    assert!(live(&t, id).await.attention.is_none());

    say(&t, id, "ask").await.unwrap();
    let v = until(&t, id, "another question", |v| open_ask(v).is_some()).await;
    assert_ne!(open_ask(&v).unwrap().id, ask.id);
    answer(&t, id, open_ask(&v).unwrap().id, Answer::Deny).await.unwrap();
    assert_eq!(answers(&until(&t, id, "the answer", idle).await), ["echo: allowed", "echo: denied"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_is_stopped_and_the_conversation_goes_on() {
    let t = T::new();
    let id = begin(&t, Tool::Claude).await;
    let pid = live(&t, id).await.pid;
    say(&t, id, "slow").await.unwrap();
    until(&t, id, "a beginning", |v| answers(v) == ["working"]).await;
    assert!(live(&t, id).await.busy);
    assert_eq!(say(&t, id, "one more").await.unwrap_err().code, codes::BUSY);
    assert_eq!(set(&t, id, Mode::Terminal).await.unwrap_err().code, codes::BUSY);
    t.call::<ChatStop>(ChatRef { session_id: id }).await.unwrap();
    let v = until(&t, id, "the stop", idle).await;
    assert_eq!(notes(&v).len(), 1);
    say(&t, id, "next").await.unwrap();
    let v = until(&t, id, "the next answer", idle).await;
    assert_eq!(answers(&v), ["working", "echo: next"]);
    assert_eq!(live(&t, id).await.pid, pid);

    // A question that nobody answers does not keep the answer from stopping.
    say(&t, id, "ask").await.unwrap();
    until(&t, id, "a question", |v| open_ask(v).is_some()).await;
    t.call::<ChatStop>(ChatRef { session_id: id }).await.unwrap();
    assert!(open_ask(&until(&t, id, "the stop", idle).await).is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cli_that_does_not_stop_is_ended_when_asked_again() {
    let t = T::new();
    let id = begin(&t, Tool::Claude).await;
    say(&t, id, "deaf").await.unwrap();
    until(&t, id, "a beginning", |v| !answers(v).is_empty()).await;
    let stop = || t.call::<ChatStop>(ChatRef { session_id: id });
    stop().await.unwrap();
    stop().await.unwrap();
    assert!(view(&t, id).await.running, "it gets time first");
    tokio::time::sleep(Duration::from_millis(4100)).await;
    stop().await.unwrap();
    let v = until(&t, id, "the end", |v| !v.running).await;
    assert!(idle(&v) && notes(&v).len() == 1, "{v:#?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cli_that_ends_says_why_and_the_next_message_starts_it_again() {
    let t = T::new();
    let id = begin(&t, Tool::Claude).await;
    say(&t, id, "die").await.unwrap();
    let v = until(&t, id, "the end", |v| !v.running && !notes(v).is_empty()).await;
    assert!(notes(&v)[0].contains("boom") && notes(&v)[0].contains('3'), "{:?}", notes(&v));
    assert!(idle(&v));
    say(&t, id, "hello").await.unwrap();
    let v = until(&t, id, "an answer", |v| idle(v) && !answers(v).is_empty()).await;
    assert_eq!(answers(&v), ["echo: hello"]);
    assert_eq!(notes(&v).len(), 1, "what was shown stays");
    let screen = t.host.sessions.screen_text(id, 100).unwrap_or_default();
    assert!(!screen.contains("boom"), "the terminal does not show it once more: {screen}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ending_a_chat_on_purpose_is_no_failure() {
    let t = T::new();
    let id = begin(&t, Tool::Claude).await;
    until(&t, id, "the start", |v| v.running).await;
    t.call::<SessionsStop>(Stop { id, force: false }).await.unwrap();
    let v = until(&t, id, "the end", |v| !v.running).await;
    assert!(notes(&v).is_empty(), "{:?}", notes(&v));
    assert!(live(&t, id).await.leftovers.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_conversation_moves_between_chat_and_terminal() {
    let t = T::new();
    let (_window, mut frames) = t.window();
    let id = begin(&t, Tool::Claude).await;
    let chat_pid = t.pid_of(id);
    while frames.try_recv().is_ok() {}
    let v = set(&t, id, Mode::Terminal).await.unwrap();
    assert_eq!((v.mode, v.running, v.since), (Mode::Terminal, true, None));
    assert_ne!(t.pid_of(id), chat_pid);
    let told = std::iter::from_fn(|| frames.try_recv().ok())
        .any(|f| matches!(f, Frame::Message(Message::Event { topic, .. }) if topic == EVENT_CHAT));
    assert!(told, "the window reads it again");
    let mut shown = false;
    for _ in 0..60 {
        shown = t.host.sessions.screen_text(id, 0).is_some_and(|s| s.contains('❯'));
        if shown {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(shown, "the CLI has its screen");
    assert_eq!(say(&t, id, "x").await.unwrap_err().code, codes::BUSY);
    // Nothing was asked of it yet: whatever it shows at its start, nothing is lost.
    assert!(live(&t, id).await.busy, "it has just drawn its screen");
    let v = set(&t, id, Mode::Chat).await.unwrap();
    assert_eq!((v.mode, v.running), (Mode::Chat, false));
    say(&t, id, "back").await.unwrap();
    let v = until(&t, id, "an answer", |v| idle(v) && !answers(v).is_empty()).await;
    assert_eq!((answers(&v), v.mode), (vec!["echo: back"], Mode::Chat));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_conversation_from_before_there_was_a_chat_goes_on_in_it() {
    let t = T::new();
    let p = StartAssistant { tool: Tool::Claude, inherit_from: None, chat: false, cols: 100, rows: 30 };
    let id = t.call::<AssistantStart>(p).await.unwrap().session.id;
    t.host.store.with(|c| c.execute("DELETE FROM assistant_chat", [])).unwrap();
    assert_eq!(view(&t, id).await.mode, Mode::Terminal, "while its terminal runs");
    t.call::<SessionsStop>(Stop { id, force: true }).await.unwrap();
    assert_eq!(view(&t, id).await.mode, Mode::Chat);
    say(&t, id, "hi").await.unwrap();
    until(&t, id, "an answer", |v| answers(v) == ["echo: hi"]).await;
}

/// The line lives only in the CLI that would be stopped.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_line_not_sent_in_the_terminal_is_not_thrown_away() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let id = project(&t, ws, Tool::Claude, None, false).await;
    let l = t.call::<SessionsAttachObserved>(Attach { id, cols: 80, rows: 24, interactive: true }).await.unwrap();
    let run = l.run.unwrap();
    let write = |b: &[u8]| runwick_host::sessions::on_run_input(&t.host, &t.ctx.client, id, run, b.to_vec());
    // What is typed shows up a moment later and makes the run look busy for a while.
    let quiet = async || {
        for _ in 0..100 {
            match set(&t, id, Mode::Chat).await {
                Err(e) if e.message.contains("답하는 중") => tokio::time::sleep(Duration::from_millis(100)).await,
                done => return done,
            }
        }
        panic!("it stays busy");
    };
    write(b"a long question");
    let refused = quiet().await.unwrap_err();
    assert_eq!(refused.code, codes::BUSY);
    assert!(refused.message.contains("보내지 않은 글"), "{}", refused.message);
    assert_eq!(live(&t, id).await.run, Some(run), "it goes on");
    write(b"\x15");
    assert_eq!(quiet().await.unwrap().mode, Mode::Chat);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn terminal_input_never_reaches_a_chat() {
    let t = T::new();
    let id = begin(&t, Tool::Claude).await;
    until(&t, id, "the start", |v| v.running).await;
    assert!(!t.host.sessions.type_into(id, b"\x1b"));
    let l = t.call::<SessionsAttachObserved>(Attach { id, cols: 80, rows: 24, interactive: true }).await.unwrap();
    runwick_host::sessions::on_run_input(&t.host, &t.ctx.client, id, l.run.unwrap(), b"raw\r".to_vec());
    // What Runwick hands over arrives as a message of its own.
    let pasted = t.host.sessions.paste_whole(id, "line 1\nline 2").unwrap();
    t.host.sessions.press_enter(id, pasted).unwrap();
    let v = until(&t, id, "an answer", |v| idle(v) && !answers(v).is_empty()).await;
    assert_eq!(answers(&v), ["echo: line 1\nline 2"]);
    assert!(matches!(&v.items[0].body, Body::Sent { by_runwick: true, .. }));
    say(&t, id, "slow").await.unwrap();
    assert!(t.host.sessions.paste_whole(id, "x").is_err(), "not while it answers");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_saved_conversation_is_resumed() {
    let t = T::new();
    let id = begin(&t, Tool::Claude).await;
    let folder = runwick_core::paths::assistant_dir();
    let conv = t.call::<SessionsGet>(ById { id }).await.unwrap().session.provider_conv_id.unwrap();
    t.call::<SessionsStop>(Stop { id, force: false }).await.unwrap();
    let old = "2020-01-01T00:00:00.000Z";
    t.host
        .store
        .with(|c| {
            c.execute(
                "INSERT INTO messages (id, session_id, project_id, workspace_id, provider_msg_id, seq, role, text, at,
                    collected_at)
                 SELECT ?1, id, project_id, workspace_id, 'k', 1, 'assistant', 'earlier', ?3, ?3 FROM sessions WHERE id = ?2",
                rusqlite::params![uuid::Uuid::new_v4(), id, old],
            )
        })
        .unwrap();
    say(&t, id, "go on").await.unwrap();
    let v = until(&t, id, "an answer", |v| answers(v) == ["echo: go on"]).await;
    let started = std::fs::read_to_string(folder.join("started.txt")).unwrap();
    let (_, resumed) = started.split_once(&format!("--resume {conv}")).expect("the same conversation");
    assert!(resumed.contains("--allowedTools Bash(runwick ctl where)"));
    let q = ConversationQuery { session_id: id, before: None, until: v.since };
    let page = t.call::<RecordsConversationPage>(q).await.unwrap();
    assert_eq!(page.messages.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(), ["earlier"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn codex_chats_the_same_way_and_keeps_its_conversation() {
    let t = T::new();
    let id = begin(&t, Tool::Codex).await;
    // Nothing was said yet, so there is nothing to go on with.
    until(&t, id, "the start", |v| v.running).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    t.call::<SessionsStop>(Stop { id, force: false }).await.unwrap();
    say(&t, id, "hello").await.unwrap();
    let v = until(&t, id, "an answer", |v| idle(v) && !answers(v).is_empty()).await;
    assert_eq!(answers(&v), ["echo: hello"]);
    say(&t, id, "ask").await.unwrap();
    let v = until(&t, id, "a question", |v| open_ask(v).is_some()).await;
    answer(&t, id, open_ask(&v).unwrap().id, Answer::Allow).await.unwrap();
    until(&t, id, "the answer", |v| idle(v) && answers(v).last() == Some(&"echo: allowed")).await;
    say(&t, id, "slow").await.unwrap();
    t.call::<ChatStop>(ChatRef { session_id: id }).await.unwrap();
    until(&t, id, "the stop", idle).await;

    let conv = t.call::<SessionsGet>(ById { id }).await.unwrap().session.provider_conv_id.expect("its id is kept");
    t.call::<SessionsStop>(Stop { id, force: false }).await.unwrap();
    say(&t, id, "go on").await.unwrap();
    until(&t, id, "an answer", |v| answers(v).last() == Some(&"echo: go on")).await;
    let started = std::fs::read_to_string(runwick_core::paths::assistant_dir().join("started.txt")).unwrap();
    assert!(started.contains(&format!("resumed {conv}")), "{started}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn codex_without_a_login_says_so_and_notices_one() {
    let t = T::new();
    let id = begin(&t, Tool::Codex).await;
    let logged_out = runwick_core::paths::assistant_dir().join(format!("logged-out-{id}"));
    std::fs::write(&logged_out, "").unwrap();
    t.call::<SessionsStop>(Stop { id, force: false }).await.unwrap();
    for _ in 0..2 {
        let e = say(&t, id, "hello").await.unwrap_err();
        assert!(e.message.contains("codex login"), "{e:?}");
    }
    assert!(t.host.sessions.paste_whole(id, "x").is_err(), "nothing is handed over that nobody answers");
    let v = view(&t, id).await;
    assert!(idle(&v) && notes(&v).len() == 1, "said once: {v:#?}");
    assert!(!v.items.iter().any(|i| matches!(i.body, Body::Sent { .. })), "the text stays with the person");
    std::fs::remove_file(&logged_out).unwrap();
    say(&t, id, "hello").await.unwrap();
    until(&t, id, "an answer", |v| idle(v) && answers(v) == ["echo: hello"]).await;
}

/// A session of a project, as a window starts it.
async fn project(t: &T, ws: uuid::Uuid, tool: Tool, parent_id: Option<SessionId>, chat: bool) -> SessionId {
    let p = StartSession {
        workspace_id: ws,
        tool,
        title: None,
        initial_prompt: None,
        parent_id,
        role: None,
        cols: 100,
        rows: 30,
        chat,
    };
    let info = t.call::<SessionsStart>(p).await.unwrap();
    assert_eq!(info.live.as_ref().and_then(|l| l.error.clone()), None);
    info.session.id
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_project_session_chats() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    for tool in [Tool::Claude, Tool::Codex] {
        let id = project(&t, ws, tool, None, true).await;
        let v = view(&t, id).await;
        assert_eq!((v.mode, v.running), (Mode::Chat, true), "{tool:?}");
        say(&t, id, "hello").await.unwrap();
        until(&t, id, "an answer", |v| idle(v) && answers(v) == ["echo: hello"]).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn workers_and_shells_have_no_chat() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let parent = project(&t, ws, Tool::Claude, None, false).await;
    for (tool, parent) in [(Tool::Claude, Some(parent)), (Tool::Shell, None)] {
        let id = project(&t, ws, tool, parent, true).await;
        assert_eq!(t.call::<ChatGet>(ChatRef { session_id: id }).await.unwrap_err().code, codes::UNSUPPORTED);
        assert_eq!(say(&t, id, "x").await.unwrap_err().code, codes::UNSUPPORTED);
        assert!(set(&t, id, Mode::Chat).await.is_err());
        assert!(t.host.sessions.type_into(id, b" "), "{tool:?} has its terminal");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_project_session_moves_between_chat_and_terminal() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let id = project(&t, ws, Tool::Claude, None, false).await;
    let v = view(&t, id).await;
    assert_eq!((v.mode, v.running), (Mode::Terminal, true));
    let v = set(&t, id, Mode::Chat).await.unwrap();
    assert_eq!((v.mode, v.running), (Mode::Chat, false));
    say(&t, id, "hi").await.unwrap();
    until(&t, id, "an answer", |v| idle(v) && answers(v) == ["echo: hi"]).await;
    let v = set(&t, id, Mode::Terminal).await.unwrap();
    assert_eq!((v.mode, v.running), (Mode::Terminal, true));
    t.call::<SessionsStop>(Stop { id, force: true }).await.unwrap();
    assert!(!set(&t, id, Mode::Chat).await.unwrap().running);
    // Nothing runs: only what the next run is to be is kept.
    let v = set(&t, id, Mode::Terminal).await.unwrap();
    assert_eq!((v.mode, v.running), (Mode::Terminal, false));
}

/// As a chat Claude Code never asks whether a folder can be trusted, and runs its hooks and servers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_folder_is_trusted_in_the_terminal_before_a_chat_runs_in_it() {
    let t = T::new();
    let (ws, dir) = t.new_repo();
    let id = project(&t, ws, Tool::Claude, None, true).await;
    let v = view(&t, id).await;
    assert_eq!((v.mode, v.running), (Mode::Terminal, true), "the terminal asks");
    let refused = |e: RpcError| assert!(e.code == codes::DENIED && e.message.contains("믿"), "{e:?}");
    refused(set(&t, id, Mode::Chat).await.unwrap_err());
    assert!(view(&t, id).await.running, "and is not cut off");
    t.call::<SessionsStop>(Stop { id, force: true }).await.unwrap();
    refused(say(&t, id, "hi").await.unwrap_err());
    assert!(!view(&t, id).await.running);

    let codex = project(&t, ws, Tool::Codex, None, true).await;
    assert_eq!(view(&t, codex).await.mode, Mode::Chat, "Codex leaves out what such a folder brings");

    trust(&dir);
    assert_eq!(set(&t, id, Mode::Chat).await.unwrap().mode, Mode::Chat);
    say(&t, id, "hi").await.unwrap();
    until(&t, id, "an answer", |v| idle(v) && answers(v) == ["echo: hi"]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_the_assistant_gets_ctl_rules() {
    let t = T::new();
    let (ws, dir) = t.repo();
    std::fs::create_dir_all(dir.join(".claude")).unwrap();
    let rules = r#"{"permissions":{"allow":["Bash(runwick ctl where)"]}}"#;
    std::fs::write(dir.join(".claude/settings.json"), rules).unwrap();
    let id = project(&t, ws, Tool::Claude, None, true).await;
    say(&t, id, "hi").await.unwrap();
    until(&t, id, "an answer", |v| idle(v) && !answers(v).is_empty()).await;
    let started = std::fs::read_to_string(dir.join("started.txt")).unwrap();
    assert!(started.contains("stream-json") && !started.contains("--allowedTools"), "{started}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_that_chats_gives_work_and_gets_the_result() {
    use runwick_core::api::collab::*;
    let t = T::new();
    let (ws, _dir) = t.repo();
    let parent = project(&t, ws, Tool::Claude, None, true).await;
    let pid = t.pid_of(parent);
    let work = Delegate {
        parent_id: None,
        workspace_id: None,
        tool: Tool::Claude,
        role: None,
        title: None,
        prompt: "review".into(),
        split: None,
        key: None,
        source: Source::Agent,
        cols: 100,
        rows: 30,
    };
    let given = t.call_from_pid::<CollabDelegate>(pid, None, work).await.unwrap();
    assert_eq!(given.worker.session.parent_id, Some(parent));
    let wait = WaitFor { id: given.worker.session.id, timeout_secs: 30 };
    let done = t.call_from_pid::<CollabWait>(pid, None, wait).await.unwrap();
    assert_eq!(done.request.status, ReqStatus::Done, "{:?}", done.request.reason);
    assert!(done.answer.unwrap_or_default().contains("ANSWER: review"));
}

/// Starts to read late, and answers with the length of the message it got.
const COUNTS: &str = r#"#!/bin/sh
IFS= read -r line
printf '%s\n' '{"type":"control_response","response":{"subtype":"success","request_id":"start","response":{}}}'
while :; do
  sleep 0.3
  n=$(head -n 1 | wc -c | tr -d ' '); [ "$n" = 0 ] && exit 0
  printf '%s\n' '{"type":"assistant","parent_tool_use_id":null,"message":{"id":"m","content":[{"type":"text","text":"'"$n"'"}]}}'
  printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"x"}'
done
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn images_reach_the_cli_whole() {
    let t = T::new();
    common::assistant::with_cli(&t, "claude", COUNTS);
    let (ws, _dir) = t.repo();
    let id = project(&t, ws, Tool::Claude, None, true).await;
    let data = "AAAA".repeat(MAX_IMAGES_TOTAL / 9);
    let images = vec![ChatImage { media_type: "image/png".into(), data: data.clone() }; 3];
    let message = ChatMessage { session_id: id, text: String::new(), images };
    t.call::<ChatSend>(message.clone()).await.unwrap();
    let v = until(&t, id, "an answer", |v| idle(v) && !answers(v).is_empty()).await;
    let got: usize = answers(&v)[0].parse().unwrap();
    assert!(got > 3 * data.len() && got < 3 * data.len() + 1000, "{got}");
    assert!(matches!(&v.items[0].body, Body::Sent { text, images: 3, .. } if text.is_empty()));

    let mut more = message;
    more.images.push(more.images[0].clone());
    assert!(t.call::<ChatSend>(more).await.unwrap_err().message.contains("11MB"));
    assert_eq!(say(&t, id, " ").await.unwrap_err().message, "보낼 글이 없어요");
}

/// What the person gets without changing a setting: no question for permission, in any folder.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_waits_for_permission_when_everything_is_allowed() {
    let t = T::new();
    t.ask_first(false);
    let (ws, dir) = t.new_repo();
    let id = project(&t, ws, Tool::Claude, None, true).await;
    assert_eq!(view(&t, id).await.mode, Mode::Chat, "nor for the folder");
    say(&t, id, "ask").await.unwrap();
    let v = until(&t, id, "the answer", |v| idle(v) && !answers(v).is_empty()).await;
    assert_eq!(answers(&v), ["echo: allowed"]);
    let started = std::fs::read_to_string(dir.join("started.txt")).unwrap();
    assert!(started.contains("--permission-mode bypassPermissions"), "{started}");
}
