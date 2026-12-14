//! What the assistant says to sessions (`ctl.send`) and how it waits for them (`ctl.wait`), with
//! fake agent CLIs that keep every byte they get. Text and Enter in the wrong place can answer a
//! CLI's question for permission, so most of this is about what must not be typed.

use runwick_core::api::assistant::*;
use runwick_core::api::collab::{
    CollabDelegate, CollabGet, CollabHold, CollabList, CollabReport, CollabSend, CollabWait, Delegate, Hold, Report,
    ReqStatus, Request, RequestId, RequestQuery, SendTo, Source, WaitFor,
};
use runwick_core::api::ctl::*;
use runwick_core::api::projects::ById;
use runwick_core::api::sessions::*;
use runwick_core::rpc::{RpcError, codes};
use runwick_host::assistant::refs;
use runwick_host::collab::engine::{Timing, delivery_text};
use runwick_host::host::Client;
use runwick_host::store::Store;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

mod common;
use common::assistant::*;
use common::*;

/// Keeps every byte it gets in `input`. It draws its input box, and then what the test puts into
/// `say` ([`say`]), which it moves away first: a new one that comes meanwhile waits for its turn. `PASTES` turns on bracketed paste, as the real CLIs do.
const KEEPS: &str = "#!/bin/sh
stty raw -echo 2>/dev/null
printf 'PASTES────────────────────\\r\\n❯ \\r\\n────────────────────\\r\\n'
(while :; do [ -f say ] && mv -f say said && cat said; sleep 0.05; done) &
exec cat > input
";

/// [`KEEPS`], but a question comes up the moment something is typed.
const ASKS_WHEN_TYPED_INTO: &str = "#!/bin/sh
stty raw -echo 2>/dev/null
printf '\\033[?2004h────────────────────\\r\\n❯ \\r\\n────────────────────\\r\\n'
dd bs=1 count=1 2>/dev/null > input
printf '\\033[2J\\033[HDo you want to allow SCREEN-WORDS?\\r\\n❯ 1. Yes\\r\\n  2. No\\r\\n'
exec cat >> input
";

/// Reads a line, stays silent for a second as a CLI that still thinks, works for another one, and
/// writes `done-<n>` when its answer is complete. Its first message works the same way.
const THINKS_FIRST: &str = "#!/bin/sh
stty -echo 2>/dev/null
printf '\\033[?2004h'
NEXT_INPUT
n=0
idle() { printf '────────────────────\\r\\n❯ \\r\\n────────────────────\\r\\n'; }
answer() { sleep 1; for i in 1 2 3 4 5; do printf 'working %s\\r\\n' \"$i\"; sleep 0.2; done; n=$((n+1)); : > done-$n; idle; }
idle
for last; do :; done
case \"$last\" in *'at the start'*) answer;; esac
while next; do answer; done
";

/// Reads a line and stays silent for 3 s, longer than any quiet a turn's end is told by, before
/// it answers and writes `answered`.
const SILENT_FIRST: &str = "#!/bin/sh
stty -echo 2>/dev/null
idle() { printf '────────────────────\\r\\n❯ \\r\\n────────────────────\\r\\n'; }
idle
while IFS= read -r line; do sleep 3; printf 'answer\\r\\n'; : > answered; idle; done
";

const APPROVAL: &str = "Do you want to allow SCREEN-WORDS to push to main?\r\n❯ 1. Yes\r\n  2. No\r\n";
const CHOICE: &str = "SCREEN-WORDS is available\r\n\r\n❯ 1. Update now\r\n  2. Skip\r\n";
const BOX: &str = "────────────────────\r\n❯ \r\n────────────────────\r\n";

fn keeps(pastes: bool) -> String {
    KEEPS.replace("PASTES", if pastes { "\\033[?2004h" } else { "" })
}

/// Have the CLI in `dir` draw a new screen.
fn say(dir: &Path, screen: &str) {
    std::fs::write(dir.join("say.new"), format!("\x1b[2J\x1b[H{screen}")).unwrap();
    std::fs::rename(dir.join("say.new"), dir.join("say")).unwrap();
}

/// What the CLI in `dir` got so far.
fn got(dir: &Path) -> String {
    String::from_utf8(std::fs::read(dir.join("input")).unwrap_or_default()).unwrap()
}

async fn soon(what: &str, ok: impl Fn() -> bool) {
    for _ in 0..200 {
        if ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {what}");
}

async fn arrives(dir: &Path, text: &str) {
    for _ in 0..200 {
        if got(dir) == text {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(got(dir), text);
}

/// What is typed for `text`: one paste, then Enter.
fn pasted(text: &str) -> String {
    format!("\x1b[200~{text}\x1b[201~\r")
}

/// Long enough for anything typed by mistake to show up.
async fn a_moment() {
    tokio::time::sleep(Duration::from_millis(400)).await;
}

/// Wait until the CLI shows its input box and has been quiet.
async fn ready(t: &T, id: SessionId) {
    soon("a CLI that waits for input", || {
        let live = t.host.sessions.live(&t.host, id).unwrap();
        live.phase == Phase::Running && !live.busy && t.host.sessions.ready_for_input(id)
    })
    .await;
}

async fn asks(t: &T, id: SessionId) {
    soon("the question", || t.host.sessions.live(&t.host, id).unwrap().attention.is_some()).await;
}

/// A repository, what `ctl` calls its folder, and the folder.
fn repo(t: &T) -> (uuid::Uuid, String, PathBuf) {
    let (ws, dir) = t.repo();
    (ws, place_of(t, ws), dir)
}

/// A session the assistant started, ready for input.
async fn own(t: &T, me: SessionId, place: &str, tool: Tool) -> Session {
    let row = ctl::<CtlSessionStart>(t, me, start_in(place, tool)).await.unwrap();
    let s = session_of(t, &row);
    if tool.is_agent() {
        ready(t, s.id).await;
    } else {
        soon("a shell", || t.host.sessions.live(&t.host, s.id).unwrap().phase == Phase::Running).await;
    }
    s
}

/// A session of the person, ready for input.
async fn persons(t: &T, ws: uuid::Uuid) -> Session {
    let s = window_start(t, ws).await.session;
    ready(t, s.id).await;
    s
}

fn text_to(t: &T, s: &Session, text: &str) -> SendText {
    SendText { target: refs::session_place(&t.host.store, s).reference, text: text.into() }
}

fn wait_for(t: &T, s: &Session, timeout_secs: u32) -> WaitTurn {
    WaitTurn { target: refs::session_place(&t.host.store, s).reference, timeout_secs }
}

/// The person at a window that holds the input of `id`.
async fn person_at(t: &T, id: SessionId) -> Arc<Client> {
    let (person, frames) = t.window();
    std::mem::forget(frames);
    t.call_on::<SessionsAttach>(&person, Attach { id, cols: 100, rows: 30, interactive: true }).await.unwrap();
    person
}

fn types(t: &T, person: &Arc<Client>, id: SessionId, keys: &str) {
    runwick_host::sessions::on_input(&t.host, person, id, keys.as_bytes().to_vec());
}

/// The error of a command that typed nothing: in the host's words, and no card more than before.
async fn refused(t: &T, me: SessionId, p: SendText, code: &str) -> RpcError {
    let cards = cards_of(t, me).await.len();
    let e = ctl::<CtlSend>(t, me, p.clone()).await.expect_err(&p.text);
    assert_eq!(e.code, code, "{:?}: {}", p.text, e.message);
    assert!(!e.message.contains("SCREEN-WORDS"), "{}", e.message);
    assert_eq!(cards_of(t, me).await.len(), cards, "{:?}", p.text);
    e
}

/// Answer the waiting card once `before` is over, which runs while it waits.
async fn allow_after(t: &T, me: SessionId, before: impl Future<Output = ()>) -> Card {
    let mut waiting = None;
    for _ in 0..200 {
        waiting = cards_of(t, me).await.into_iter().find(|c| c.status == CardStatus::Waiting);
        if waiting.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let id = waiting.expect("no card waited").id;
    before.await;
    t.call::<AssistantDecide>(Decide { card_id: id, allow: true }).await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_the_assistant_started_takes_its_messages_without_asking() {
    let t = T::new();
    let (_ws, place, dir) = repo(&t);
    let me = assistant(&t).await;
    with_cli(&t, "claude", &keeps(true));
    let s = own(&t, me, &place, Tool::Claude).await;
    nobody_answers(&t);
    let text = "로그인 화면을 고쳐 줘\n\n\t그리고 테스트도 돌려 줘";
    let sent = ctl::<CtlSend>(&t, me, text_to(&t, &s, text)).await.unwrap();
    assert_eq!(sent.receipt, None);
    assert!(sent.session.mine && sent.session.state != SessionState::Stopped);
    assert_eq!(session_of(&t, &sent.session).id, s.id);
    arrives(&dir, &pasted(text)).await;

    let card = cards_of(&t, me).await.remove(0);
    assert_eq!((card.kind, card.status, card.can_undo), (CardKind::Send, CardStatus::Done, false));
    assert_eq!(card.target, target_of(&s));
    assert!(card.summary.ends_with(&s.title), "{}", card.summary);
    let detail = card.detail.unwrap();
    assert!(detail.contains(&place) && detail.ends_with(&format!("\n{text}")), "{detail}");
    // Once more: the first one was sent with Enter, so nothing is left in its line.
    ctl::<CtlSend>(&t, me, text_to(&t, &s, "more")).await.unwrap();
    arrives(&dir, &format!("{}{}", pasted(text), pasted("more"))).await;

    refused(&t, me, text_to(&t, &s, " \u{200b}\n"), codes::INVALID).await;
    refused(&t, me, text_to(&t, &s, &"가".repeat(12_000)), codes::INVALID).await;
    // A card that cannot be stored does not hide that the text is on its way.
    let no_cards = "CREATE TRIGGER no_cards BEFORE INSERT ON assistant_cards BEGIN SELECT RAISE(ABORT, 'full'); END;";
    t.host.store.with(|c| c.execute_batch(no_cards)).unwrap();
    let e = refused(&t, me, text_to(&t, &s, "last"), codes::INTERNAL).await;
    assert!(e.message.contains("보냈지만"), "{}", e.message);
    arrives(&dir, &[pasted(text), pasted("more"), pasted("last")].concat()).await;
    // Nothing runs, so nothing can be typed.
    end(&t, s.id).await;
    let e = refused(&t, me, text_to(&t, &s, "anybody?"), codes::INVALID).await;
    assert!(e.message.contains("실행 중이 아니"), "{}", e.message);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn typing_into_the_persons_session_needs_permission() {
    let t = T::new();
    let (ws, place, dir) = repo(&t);
    let me = assistant(&t).await;
    with_cli(&t, "claude", &keeps(true));
    let s = persons(&t, ws).await;
    let text = format!("첫 줄\n{}\n마지막 줄", "긴 글 ".repeat(1000).trim());
    let (out, card) = asked_with_card::<CtlSend>(&t, me, text_to(&t, &s, &text), false).await;
    assert_eq!(out.unwrap_err().code, codes::DECLINED);
    assert_eq!((card.kind, card.status, card.target), (CardKind::Send, CardStatus::Denied, target_of(&s)));
    let detail = card.detail.unwrap();
    assert!(detail.contains(&place) && detail.ends_with(&format!("\n{text}")), "{detail}");
    a_moment().await;
    assert_eq!(got(&dir), "");

    let (out, card) = asked_with_card::<CtlSend>(&t, me, text_to(&t, &s, &text), true).await;
    let sent = out.unwrap();
    assert_eq!((sent.receipt, sent.session.mine), (None, false));
    assert_eq!((card.status, card.can_undo), (CardStatus::Done, false));
    arrives(&dir, &pasted(&text)).await;
    // Another assistant's session is not this one's either.
    let other = assistant(&t).await;
    mark_owned(&t, s.id, other);
    let (out, _) = asked_with_card::<CtlSend>(&t, me, text_to(&t, &s, "mine?"), false).await;
    assert_eq!(out.unwrap_err().code, codes::DECLINED);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_message_to_a_worker_is_queued_like_collab_send() {
    let t = T::new();
    let (_ws, place, dir) = repo(&t);
    let me = assistant(&t).await;
    nobody_answers(&t);
    let row = ctl::<CtlDelegate>(&t, me, work(&place, Tool::Claude, "first")).await.unwrap();
    let worker = session_of(&t, &row.session);
    // Typed into at once it would mix with the first task: it waits for the end of that.
    let sent = ctl::<CtlSend>(&t, me, text_to(&t, &worker, " then this\u{200b}\r\n")).await.unwrap();
    let receipt = sent.receipt.expect("the work it became");
    assert!(sent.session.mine && receipt != row.receipt);
    let q = RequestQuery { worker_id: Some(worker.id), ..Default::default() };
    let all = t.call::<CollabList>(q).await.unwrap();
    let r = all.iter().find(|r| r.receipt() == receipt).unwrap();
    assert_eq!((r.parent_id, r.source, r.prompt.as_str()), (Some(me), Source::Agent, "then this"));
    assert_eq!(r.status, ReqStatus::Queued);
    let first: RequestId = all.iter().find(|r| r.receipt() == row.receipt).unwrap().id;

    let card = cards_of(&t, me).await.remove(0);
    assert_eq!((card.kind, card.status, card.can_undo), (CardKind::Send, CardStatus::Done, false));
    assert_eq!(card.target, target_of(&worker));
    assert!(card.detail.unwrap().ends_with("\nthen this"));
    let second = t.until(r.id, "the follow-up", |r| r.status == ReqStatus::Done).await;
    let first = t.until(first, "the first task", |r| r.status == ReqStatus::Done).await;
    assert!(second.delivered_at.unwrap() >= first.finished_at.unwrap());
    assert!(std::fs::read_to_string(dir.join("got-2.txt")).unwrap().starts_with("then this"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_is_typed_while_a_question_is_on_the_screen() {
    let t = T::new();
    let (_ws, place, dir) = repo(&t);
    let (persons_ws, _, persons_dir) = repo(&t);
    let me = assistant(&t).await;
    with_cli(&t, "claude", &keeps(true));
    let mine = own(&t, me, &place, Tool::Claude).await;
    let theirs = persons(&t, persons_ws).await;
    for question in [APPROVAL, CHOICE] {
        // Refused before anybody is asked, also where the person would be.
        for (s, dir) in [(&mine, &dir), (&theirs, &persons_dir)] {
            say(dir, question);
            asks(&t, s.id).await;
            for text in ["1", "hello"] {
                let e = refused(&t, me, text_to(&t, s, text), codes::BUSY).await;
                assert!(e.message.contains("답을 기다리"), "{}", e.message);
            }
        }
        for (s, dir) in [(&mine, &dir), (&theirs, &persons_dir)] {
            say(dir, BOX);
            ready(&t, s.id).await;
        }
        // It comes up while the card waits. The person allowed a text, and not an answer.
        let send = ctl::<CtlSend>(&t, me, text_to(&t, &theirs, "1"));
        let (out, answered) = tokio::join!(
            send,
            allow_after(&t, me, async {
                say(&persons_dir, question);
                asks(&t, theirs.id).await;
            })
        );
        let e = out.unwrap_err();
        assert!(e.code == codes::BUSY && e.message.contains("답을 기다리"), "{e:?}");
        let card = card(&t, me, answered.id).await;
        assert_eq!(card.status, CardStatus::Failed);
        assert!(!serde_json::to_string(&card).unwrap().contains("SCREEN-WORDS"));
        say(&persons_dir, BOX);
        ready(&t, theirs.id).await;
    }
    // A question that nothing recognises leaves no input box either.
    say(&dir, "Some other program\r\n(y/n) ");
    soon("the new screen", || !t.host.sessions.ready_for_input(mine.id)).await;
    soon("a quiet screen", || !t.host.sessions.live(&t.host, mine.id).unwrap().busy).await;
    refused(&t, me, text_to(&t, &mine, "y"), codes::BUSY).await;
    a_moment().await;
    assert_eq!((got(&dir).as_str(), got(&persons_dir).as_str()), ("", ""), "not a single byte");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn enter_is_not_pressed_on_a_question_that_follows_the_text() {
    let timing = Timing { enter_delay: Duration::from_secs(2), ..fast() };
    let t = T::with_timing(Store::open_in_memory().unwrap(), timing);
    let (_ws, place, dir) = repo(&t);
    let me = assistant(&t).await;
    with_cli(&t, "claude", ASKS_WHEN_TYPED_INTO);
    let s = own(&t, me, &place, Tool::Claude).await;
    let e = ctl::<CtlSend>(&t, me, text_to(&t, &s, "go on")).await.unwrap_err();
    assert_eq!(e.code, codes::BUSY);
    assert!(e.message.contains("입력줄에 남") && !e.message.contains("SCREEN-WORDS"), "{}", e.message);
    // It changed something there, so a card says so.
    let card = cards_of(&t, me).await.remove(0);
    assert_eq!((card.kind, card.status), (CardKind::Send, CardStatus::Failed));
    assert!(card.error.unwrap().contains("입력줄에 남"));
    a_moment().await;
    assert_eq!(got(&dir), "\x1b[200~go on\x1b[201~", "the text, and no Enter");
    assert!(t.host.sessions.typed_line(s.id), "nothing else is put behind it");

    // The person begins to type in between: Enter would send their words too.
    let (_ws, place, dir) = repo(&t);
    with_cli(&t, "claude", &keeps(true));
    let s = own(&t, me, &place, Tool::Claude).await;
    let person = person_at(&t, s.id).await;
    let send = ctl::<CtlSend>(&t, me, text_to(&t, &s, "go on"));
    let typing = async {
        soon("the text", || got(&dir).ends_with("\x1b[201~")).await;
        types(&t, &person, s.id, " but");
    };
    let (out, ()) = tokio::join!(send, typing);
    let e = out.unwrap_err();
    assert!(e.code == codes::BUSY && e.message.contains("입력줄에 남"), "{e:?}");
    assert_eq!(cards_of(&t, me).await.remove(0).status, CardStatus::Failed);
    a_moment().await;
    assert_eq!(got(&dir), "\x1b[200~go on\x1b[201~ but");
}

/// The engine delivers into the same sessions: check, text and Enter are one delivery.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_message_waits_for_a_delivery_and_a_card_holds_up_none() {
    let t = T::new();
    let (_ws, place, dir) = repo(&t);
    let me = assistant(&t).await;
    with_cli(&t, "claude", &keeps(true));
    let mine = own(&t, me, &place, Tool::Claude).await;
    let deliveries = runwick_host::collab::engine::of(&t.host);
    let delivering = deliveries.assign.lock().await;
    let send = ctl::<CtlSend>(&t, me, text_to(&t, &mine, "after it"));
    let delivery = async {
        a_moment().await;
        assert_eq!(got(&dir), "");
        // What it finds once it is its turn counts, not what it found before.
        say(&dir, APPROVAL);
        asks(&t, mine.id).await;
        drop(delivering);
    };
    let (out, ()) = tokio::join!(send, delivery);
    assert_eq!(out.unwrap_err().code, codes::BUSY);
    say(&dir, BOX);

    let (ws, _, theirs_dir) = repo(&t);
    let theirs = persons(&t, ws).await;
    let send = ctl::<CtlSend>(&t, me, text_to(&t, &theirs, "hello"));
    let free = async { assert!(deliveries.assign.try_lock().is_ok(), "nothing is held while the card waits") };
    let (out, _) = tokio::join!(send, allow_after(&t, me, free));
    out.unwrap();
    arrives(&theirs_dir, &pasted("hello")).await;
    ready(&t, theirs.id).await;
    // Its tab was closed while the card waited.
    let send = ctl::<CtlSend>(&t, me, text_to(&t, &theirs, "still there?"));
    let close = async {
        let hide = SessionUpdate { id: theirs.id, hidden: Some(true), ..Default::default() };
        t.call::<SessionsUpdate>(hide).await.unwrap();
    };
    let (out, _) = tokio::join!(send, allow_after(&t, me, close));
    assert_eq!(out.unwrap_err().code, codes::NOT_FOUND);
    a_moment().await;
    assert_eq!((got(&dir), got(&theirs_dir)), (String::new(), pasted("hello")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_is_typed_while_the_person_types_there() {
    let timing = Timing { human_quiet: Duration::from_secs(3), ..fast() };
    let t = T::with_timing(Store::open_in_memory().unwrap(), timing);
    let (_ws, place, dir) = repo(&t);
    let (persons_ws, _, persons_dir) = repo(&t);
    let me = assistant(&t).await;
    with_cli(&t, "claude", &keeps(true));
    let mine = own(&t, me, &place, Tool::Claude).await;
    let theirs = persons(&t, persons_ws).await;
    let person = person_at(&t, mine.id).await;
    types(&t, &person, mine.id, "half a ");
    let e = refused(&t, me, text_to(&t, &mine, "go on"), codes::BUSY).await;
    assert!(e.message.contains("입력하고 있"), "{}", e.message);
    // Long after the last key the line is still not sent.
    tokio::time::sleep(Duration::from_millis(3200)).await;
    let e = refused(&t, me, text_to(&t, &mine, "go on"), codes::BUSY).await;
    assert!(e.message.contains("보내지 않은 글"), "{}", e.message);
    types(&t, &person, mine.id, "thought\r");
    refused(&t, me, text_to(&t, &mine, "go on"), codes::BUSY).await;
    a_moment().await;
    assert_eq!(got(&dir), "half a thought\r");
    tokio::time::sleep(Duration::from_secs(3)).await;
    ctl::<CtlSend>(&t, me, text_to(&t, &mine, "go on")).await.unwrap();
    arrives(&dir, &format!("half a thought\r{}", pasted("go on"))).await;

    // The person starts to type while the card waits.
    let person = person_at(&t, theirs.id).await;
    let send = ctl::<CtlSend>(&t, me, text_to(&t, &theirs, "go on"));
    let typing = async { types(&t, &person, theirs.id, "rm -r") };
    let (out, _) = tokio::join!(send, allow_after(&t, me, typing));
    assert_eq!(out.unwrap_err().code, codes::BUSY);
    a_moment().await;
    assert_eq!(got(&persons_dir), "rm -r");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_shell_always_asks_and_takes_one_line() {
    let t = T::new();
    let (ws, place, dir) = repo(&t);
    let me = assistant(&t).await;
    let mine = own(&t, me, &place, Tool::Shell).await;
    let theirs = t.parent(ws).await;
    let theirs = runwick_host::sessions::session_record(&t.host.store, theirs).unwrap();
    for (s, name) in [(&mine, "mine"), (&theirs, "theirs")] {
        // A path is an ordinary command here.
        let command = format!("/usr/bin/touch {name}");
        let p = text_to(&t, s, &command);
        let (out, card) = asked_with_card::<CtlSend>(&t, me, p.clone(), false).await;
        assert_eq!(out.unwrap_err().code, codes::DECLINED);
        assert!(card.detail.unwrap().ends_with(&format!("\n{command}")));
        a_moment().await;
        assert!(!dir.join(name).exists());
        let sent = asked::<CtlSend>(&t, me, p, true).await.unwrap();
        assert_eq!((sent.receipt, sent.session.tool), (None, Tool::Shell));
        soon("the command", || dir.join(name).exists()).await;
        for text in ["echo a\necho b", "echo a\r\necho b", "echo a\tb", "echo a\u{2028}echo b"] {
            let e = refused(&t, me, text_to(&t, s, text), codes::INVALID).await;
            assert!(e.message.contains("한 줄"), "{}", e.message);
        }
        // Another program has the terminal: the line would be its input.
        assert!(t.host.sessions.type_into(s.id, b"sleep 60\r"));
        soon("a job", || t.host.sessions.live(&t.host, s.id).unwrap().foreground_job).await;
        let e = refused(&t, me, text_to(&t, s, "touch never"), codes::BUSY).await;
        assert!(e.message.contains("다른 프로그램"), "{}", e.message);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn commands_of_the_cli_are_refused() {
    let t = T::new();
    let (ws, place, dir) = repo(&t);
    let me = assistant(&t).await;
    let row = ctl::<CtlDelegate>(&t, me, work(&place, Tool::Codex, "stay open")).await.unwrap();
    let worker = session_of(&t, &row.session);
    with_cli(&t, "claude", &keeps(true));
    let mine = own(&t, me, &place, Tool::Claude).await;
    for mark in ['!', '/', '#', '！', '／', '＃'] {
        for front in ["", " \n\t ", "\u{200b}", "\n\u{feff}\u{2060} \r\n"] {
            let text = format!("{front}{mark}touch owned");
            for s in [&mine, &worker] {
                let e = refused(&t, me, text_to(&t, s, &text), codes::INVALID).await;
                assert!(e.message.contains("낱말로 시작"), "{}", e.message);
            }
        }
    }
    a_moment().await;
    assert_eq!(got(&dir), "");

    // The collaboration command has no such check and no card: it is closed to the assistant.
    let follow_up = |worker_id, parent, prompt: &str| SendTo {
        worker_id,
        parent_id: Some(parent),
        prompt: prompt.into(),
        now: false,
        key: None,
        source: Source::Agent,
    };
    let count = || async {
        let q = RequestQuery { worker_id: Some(worker.id), ..Default::default() };
        t.call::<CollabList>(q).await.unwrap().len()
    };
    for now in [false, true] {
        let p = SendTo { now, ..follow_up(worker.id, me, "!touch owned") };
        for e in [
            t.call_as::<CollabSend>(Some(me), p.clone()).await.unwrap_err(),
            t.call_from_pid::<CollabSend>(t.pid_of(me), None, p).await.unwrap_err(),
        ] {
            assert_eq!(e.code, codes::DENIED);
            assert!(e.message.contains("runwick ctl send"), "{}", e.message);
        }
    }
    assert_eq!(count().await, 1, "nothing was queued");
    // The person in the window, and other sessions with their own workers, keep it.
    t.call::<CollabSend>(follow_up(worker.id, me, "from the window")).await.unwrap();
    assert_eq!(count().await, 2);
    let parent = t.parent(ws).await;
    let theirs = Delegate {
        parent_id: Some(parent),
        workspace_id: None,
        tool: Tool::Codex,
        role: None,
        title: None,
        prompt: "theirs".into(),
        split: None,
        key: None,
        source: Source::Agent,
        cols: 100,
        rows: 30,
    };
    let theirs = t.call_as::<CollabDelegate>(Some(parent), theirs).await.unwrap().worker.session.id;
    t.call_as::<CollabSend>(Some(parent), follow_up(theirs, parent, "/review")).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_text_arrives_as_the_card_shows_it() {
    let t = T::new();
    let (_ws, place, dir) = repo(&t);
    let (_, plain_place, plain_dir) = repo(&t);
    let me = assistant(&t).await;
    with_cli(&t, "claude", &keeps(true));
    let s = own(&t, me, &place, Tool::Claude).await;
    with_cli(&t, "claude", &keeps(false));
    let plain = own(&t, me, &plain_place, Tool::Claude).await;
    let shown_in_card = || async { cards_of(&t, me).await.remove(0).detail.unwrap() };

    let text = " run\u{200b} the\x1b[201~\r tests\u{e0041}\r\n\r\nthen\u{2028}stop ❤\u{fe0f}\r\n ";
    let shown = "run the[201~\n tests\n\nthen\nstop ❤\u{fe0f}";
    ctl::<CtlSend>(&t, me, text_to(&t, &s, text)).await.unwrap();
    assert!(shown_in_card().await.ends_with(&format!("\n{shown}")), "{:?}", shown_in_card().await);
    arrives(&dir, &pasted(shown)).await;

    // Without bracketed paste a line break would be Enter, and a tab a key.
    for text in ["one\ntwo", "one\r\ntwo", "one\u{2028}two", "one\ttwo"] {
        let e = refused(&t, me, text_to(&t, &plain, text), codes::INVALID).await;
        assert!(e.message.contains("한 줄"), "{}", e.message);
    }
    ctl::<CtlSend>(&t, me, text_to(&t, &plain, "\r\n one\u{200b}  line \n")).await.unwrap();
    assert!(shown_in_card().await.ends_with("\none  line"));
    arrives(&plain_dir, "one  line\r").await;
}

// --- Waiting ---

/// What a wait came to, and how long it took.
async fn waited(t: &T, me: SessionId, p: WaitTurn) -> (Waited, Duration) {
    let began = Instant::now();
    let out = tokio::time::timeout(Duration::from_secs(40), ctl::<CtlWait>(t, me, p)).await.expect("it ends");
    (out.unwrap(), began.elapsed())
}

/// Record for `id` that a turn ended now, as its CLI's transcript would.
fn turn_ends(t: &T, id: SessionId) {
    let at = runwick_host::store::ts_to_sql(&runwick_core::now());
    t.host
        .store
        .with(|c| {
            c.execute(
                "INSERT INTO record_sources (session_id, path, state, turn_ended_at) VALUES (?1, '/none', 'ok', ?2)
                 ON CONFLICT (session_id) DO UPDATE SET turn_ended_at = ?2",
                rusqlite::params![id, at],
            )
        })
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn waiting_right_after_a_message_does_not_end_at_once() {
    let t = T::new();
    let (ws, place, dir) = repo(&t);
    let me = assistant(&t).await;
    nobody_answers(&t);
    with_cli(&t, "claude", &with_next_input(THINKS_FIRST));
    // The first message of a new session counts like one that was typed.
    let p = StartIn { prompt: Some("work at the start".into()), ..start_in(&place, Tool::Claude) };
    let s = session_of(&t, &ctl::<CtlSessionStart>(&t, me, p).await.unwrap());
    for n in 1..=3 {
        let (w, _) = waited(&t, me, wait_for(&t, &s, 30)).await;
        assert!(dir.join(format!("done-{n}")).exists(), "answer {n} is complete");
        assert_eq!((w.timed_out, w.session.state), (false, SessionState::Idle));
        assert_eq!(session_of(&t, &w.session).id, s.id);
        // It has ended already.
        let (w, took) = waited(&t, me, wait_for(&t, &s, 30)).await;
        assert!(!w.timed_out && took < Duration::from_secs(2), "{took:?}");
        ctl::<CtlSend>(&t, me, text_to(&t, &s, "again")).await.unwrap();
    }
    // Where it sent nothing it waits only for the work that goes on.
    let theirs = persons(&t, ws).await;
    let (w, took) = waited(&t, me, wait_for(&t, &theirs, 30)).await;
    assert!(!w.timed_out && took < Duration::from_secs(1), "{took:?}");
    assert!(t.host.sessions.type_into(theirs.id, b"the person's\r"));
    soon("its work", || t.host.sessions.live(&t.host, theirs.id).unwrap().busy).await;
    let (w, _) = waited(&t, me, wait_for(&t, &theirs, 30)).await;
    assert!(!w.timed_out && w.session.state == SessionState::Idle);

    // The work of a worker, its follow-ups included.
    let row = ctl::<CtlDelegate>(&t, me, work(&place, Tool::Claude, "first")).await.unwrap();
    let worker = session_of(&t, &row.session);
    let sent = ctl::<CtlSend>(&t, me, text_to(&t, &worker, "second")).await.unwrap();
    let (w, _) = waited(&t, me, wait_for(&t, &worker, 30)).await;
    assert!(!w.timed_out && w.session.mine);
    let q = RequestQuery { worker_id: Some(worker.id), ..Default::default() };
    let all = t.call::<CollabList>(q).await.unwrap();
    assert!(all.len() == 2 && all.iter().all(|r| r.status == ReqStatus::Done), "{all:?}");
    assert!(all.iter().any(|r| Some(r.receipt()) == sent.receipt));
    assert_eq!(waited(&t, me, wait_for(&t, &worker, 30)).await.0.session.state, SessionState::Idle);
}

/// The record tells the end of a turn where the CLI left one, and only of the turn that followed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn waiting_follows_the_record_of_the_turn() {
    let timing = Timing { quiet_done: Duration::from_secs(600), ..fast() };
    let t = T::with_timing(Store::open_in_memory().unwrap(), timing);
    let (_ws, place, _dir) = repo(&t);
    let me = assistant(&t).await;
    with_cli(&t, "claude", &keeps(true));
    let s = own(&t, me, &place, Tool::Claude).await;
    turn_ends(&t, s.id);
    tokio::time::sleep(Duration::from_millis(50)).await;
    ctl::<CtlSend>(&t, me, text_to(&t, &s, "go on")).await.unwrap();
    let (w, _) = waited(&t, me, wait_for(&t, &s, 1)).await;
    assert!(w.timed_out, "that turn had ended before the message");
    let wait = waited(&t, me, wait_for(&t, &s, 30));
    let ends = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        turn_ends(&t, s.id);
    };
    let ((w, took), ()) = tokio::join!(wait, ends);
    assert!(!w.timed_out && took >= Duration::from_millis(500), "{took:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn waiting_ends_when_the_session_asks_the_person() {
    let timing = Timing { quiet_done: Duration::from_secs(600), ..fast() };
    let t = T::with_timing(Store::open_in_memory().unwrap(), timing);
    let (ws, place, dir) = repo(&t);
    let me = assistant(&t).await;
    let row = ctl::<CtlDelegate>(&t, me, work(&place, Tool::Claude, "approve this")).await.unwrap();
    let worker = session_of(&t, &row.session);
    with_cli(&t, "claude", &keeps(true));
    let s = own(&t, me, &place, Tool::Claude).await;
    for _ in 0..2 {
        ctl::<CtlSend>(&t, me, text_to(&t, &s, "go on")).await.unwrap();
        let wait = waited(&t, me, wait_for(&t, &s, 30));
        let question = async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            say(&dir, APPROVAL);
        };
        let ((w, took), ()) = tokio::join!(wait, question);
        assert_eq!((w.timed_out, w.session.state), (false, SessionState::Waiting));
        assert!(took >= Duration::from_millis(400), "{took:?}");
        assert!(!serde_json::to_string(&w).unwrap().contains("SCREEN-WORDS"));
        say(&dir, BOX);
        ready(&t, s.id).await;
    }
    // A worker that needs the person.
    let (w, _) = waited(&t, me, wait_for(&t, &worker, 30)).await;
    assert_eq!((w.timed_out, w.session.state), (false, SessionState::Waiting));
    // And one that does not run any more, or never did.
    ctl::<CtlSend>(&t, me, text_to(&t, &s, "go on")).await.unwrap();
    let (wait, ()) = tokio::join!(waited(&t, me, wait_for(&t, &s, 30)), end(&t, s.id));
    assert_eq!((wait.0.timed_out, wait.0.session.state), (false, SessionState::Stopped));

    let shell = runwick_host::sessions::session_record(&t.host.store, t.parent(ws).await).unwrap();
    let e = ctl::<CtlWait>(&t, me, wait_for(&t, &shell, 1)).await.unwrap_err();
    assert_eq!(e.code, codes::INVALID);
    let e = ctl::<CtlWait>(&t, me, WaitTurn { target: "s:00000000".into(), timeout_secs: 1 }).await.unwrap_err();
    assert_eq!(e.code, codes::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn waiting_gives_up_after_its_time() {
    let timing = Timing { quiet_done: Duration::from_secs(600), ..fast() };
    let t = T::with_timing(Store::open_in_memory().unwrap(), timing);
    let (_ws, place, _dir) = repo(&t);
    let me = assistant(&t).await;
    with_cli(&t, "claude", &keeps(true));
    let s = own(&t, me, &place, Tool::Claude).await;
    ctl::<CtlSend>(&t, me, text_to(&t, &s, "go on")).await.unwrap();
    for secs in [0, 1, 2] {
        let (w, took) = waited(&t, me, wait_for(&t, &s, secs)).await;
        assert!(w.timed_out && w.session.state != SessionState::Stopped);
        let least = Duration::from_secs(secs.max(1).into());
        assert!(took >= least && took < least + Duration::from_secs(5), "{secs}: {took:?}");
    }
    // It holds up nothing else meanwhile.
    let wait = waited(&t, me, wait_for(&t, &s, 3));
    let others = async {
        let began = Instant::now();
        ctl::<CtlSend>(&t, me, text_to(&t, &s, "meanwhile")).await.unwrap();
        ctl::<CtlDelegate>(&t, me, work(&place, Tool::Codex, "meanwhile")).await.unwrap();
        began.elapsed()
    };
    let ((w, _), took) = tokio::join!(wait, others);
    assert!(w.timed_out && took < Duration::from_secs(3), "{took:?}");
    // The command was given up (Ctrl-C in the CLI): nobody waits any more.
    let (client, frames) = t.connect();
    client.set_peer_pid(t.pid_of(me));
    let began = Instant::now();
    let wait = t.call_on::<CtlWait>(&client, wait_for(&t, &s, 3600));
    let leaves = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        drop(frames);
    };
    let (out, ()) = tokio::time::timeout(Duration::from_secs(10), async { tokio::join!(wait, leaves) }).await.unwrap();
    assert!(out.is_err() && began.elapsed() >= Duration::from_millis(300));
}

/// Nothing printed after the text is no turn's end, however long it lasts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_silent_cli_is_not_done_before_it_answers() {
    let t = T::new();
    let (_ws, place, dir) = repo(&t);
    let me = assistant(&t).await;
    with_cli(&t, "claude", SILENT_FIRST);
    let s = own(&t, me, &place, Tool::Claude).await;
    ctl::<CtlSend>(&t, me, text_to(&t, &s, "go on")).await.unwrap();
    let (w, took) = waited(&t, me, wait_for(&t, &s, 30)).await;
    assert!(!w.timed_out && took >= Duration::from_secs(3), "{took:?}");
    assert!(dir.join("answered").exists());
}

/// Where the CLI keeps a record of its turns, a quiet screen ends no wait.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_a_record_only_its_turn_end_counts() {
    let t = T::new();
    let (_ws, place, dir) = repo(&t);
    let me = assistant(&t).await;
    with_cli(&t, "claude", &keeps(true));
    let s = own(&t, me, &place, Tool::Claude).await;
    turn_ends(&t, s.id);
    tokio::time::sleep(Duration::from_millis(50)).await;
    ctl::<CtlSend>(&t, me, text_to(&t, &s, "go on")).await.unwrap();
    tokio::time::sleep(Duration::from_millis(800)).await;
    say(&dir, &format!("an answer\r\n{BOX}"));
    let (w, took) = waited(&t, me, wait_for(&t, &s, 4)).await;
    assert!(w.timed_out, "the screen was quiet long enough, and the record told no end: {took:?}");
    turn_ends(&t, s.id);
    let (w, took) = waited(&t, me, wait_for(&t, &s, 30)).await;
    assert!(!w.timed_out && took < Duration::from_secs(2), "{took:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_was_sent_is_forgotten_when_the_run_ends() {
    let t = T::new();
    let (_ws, place, _dir) = repo(&t);
    let me = assistant(&t).await;
    with_cli(&t, "claude", &keeps(true));
    let s = own(&t, me, &place, Tool::Claude).await;
    ctl::<CtlSend>(&t, me, text_to(&t, &s, "go on")).await.unwrap();
    assert!(t.host.assistant.last_sent(s.id).is_some());
    end(&t, s.id).await;
    soon("forgotten", || t.host.assistant.last_sent(s.id).is_none()).await;
}

// What the engine types into a worker, a follow-up of the assistant or any delegated task, goes by
// the checks of `ctl.send`, at the last moment.

/// Every git command in a folder waits until the test lets it go on: `.git/HEAD` becomes a pipe
/// that git reads and that is fed only after [`HeldGit::go`]. Dropped, HEAD is a file again.
struct HeldGit {
    go: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    /// How many times git read HEAD after `go`.
    served: Arc<AtomicUsize>,
    feeder: Option<std::thread::JoinHandle<()>>,
}

impl HeldGit {
    fn new(dir: &Path) -> HeldGit {
        let head = dir.join(".git/HEAD");
        let text = std::fs::read(&head).unwrap();
        std::fs::remove_file(&head).unwrap();
        assert!(std::process::Command::new("mkfifo").arg(&head).status().unwrap().success());
        let (go, stop, served) =
            (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)), Arc::new(AtomicUsize::new(0)));
        let (go2, stop2, served2) = (go.clone(), stop.clone(), Arc::clone(&served));
        let feeder = std::thread::spawn(move || {
            while !stop2.load(Ordering::SeqCst) {
                // Opened without waiting, it fails while no git reads.
                let open = || std::fs::OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(&head);
                if go2.load(Ordering::SeqCst)
                    && let Ok(mut pipe) = open()
                {
                    let _ = pipe.write_all(&text);
                    served2.fetch_add(1, Ordering::SeqCst);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            let file = head.with_extension("file");
            std::fs::write(&file, &text).unwrap();
            std::fs::rename(&file, &head).unwrap();
        });
        HeldGit { go, stop, served, feeder: Some(feeder) }
    }

    fn go(&self) {
        self.go.store(true, Ordering::SeqCst);
    }

    fn served(&self) -> usize {
        self.served.load(Ordering::SeqCst)
    }
}

impl Drop for HeldGit {
    fn drop(&mut self) {
        self.go();
        self.stop.store(true, Ordering::SeqCst);
        if let Some(f) = self.feeder.take() {
            let _ = f.join();
        }
    }
}

/// The text of `r` as the engine types it with guidance on.
async fn typed_task(t: &T, worker: SessionId) -> (RequestId, String) {
    let r = work_of(t, worker).await;
    (r.id, delivery_text(&r, true))
}

/// The engine looks at the worker, then runs git for the state of the folder, then types: a
/// question that comes up while git runs is seen before anything is typed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_question_while_the_engine_looks_at_the_folder_holds_the_task_back() {
    let t = T::new();
    let (_ws, place, dir) = repo(&t);
    let me = assistant(&t).await;
    with_cli(&t, "claude", &keeps(true));
    t.call::<CollabHold>(Hold { parent_id: me, held: true }).await.unwrap();
    let row = ctl::<CtlDelegate>(&t, me, work(&place, Tool::Claude, "first task")).await.unwrap();
    let worker = session_of(&t, &row.session);
    ready(&t, worker.id).await;
    let (id, text) = typed_task(&t, worker.id).await;
    let git = HeldGit::new(&dir);
    t.call::<CollabHold>(Hold { parent_id: me, held: false }).await.unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
    say(&dir, APPROVAL);
    asks(&t, worker.id).await;
    git.go();
    let held = t.until(id, "held back", |r| r.reason.as_deref().unwrap_or("").contains("답변을 기다려요")).await;
    assert!(git.served() > 0, "the engine was in git when the question came up");
    assert_eq!(held.status, ReqStatus::Queued);
    a_moment().await;
    assert_eq!(got(&dir), "", "not a byte");
    drop(git);

    // Answered, the task goes in once, whole, and from the folder as it is then.
    std::fs::write(dir.join("between.txt"), "made meanwhile\n").unwrap();
    say(&dir, BOX);
    arrives(&dir, &pasted(&text)).await;
    let sent = t.until(id, "delivered", |r| r.status != ReqStatus::Queued).await;
    assert_eq!((sent.status, sent.attempt), (ReqStatus::Delivered, 1));
    let start = start_tree(&t, id).unwrap();
    assert!(start.contains("between.txt"), "{start}");
    a_moment().await;
    assert_eq!(got(&dir), pasted(&text));
}

/// Text the engine put in without Enter is not followed: its work fails at once, says why in the
/// host's words, and holds the worker no longer.
const NOT_FOLLOWED: &str = "따라가지 않아요";

/// The request a follow-up of the assistant became.
async fn task_of(t: &T, worker: SessionId, receipt: &str) -> Request {
    let q = RequestQuery { worker_id: Some(worker), ..Default::default() };
    t.call::<CollabList>(q).await.unwrap().into_iter().find(|r| r.receipt() == receipt).unwrap()
}

async fn follow_up(t: &T, me: SessionId, worker: &Session, text: &str) -> Request {
    let receipt = ctl::<CtlSend>(t, me, text_to(t, worker, text)).await.unwrap().receipt.expect("the work it became");
    task_of(t, worker.id, &receipt).await
}

fn start_tree(t: &T, id: RequestId) -> Option<String> {
    t.host
        .store
        .with(|c| c.query_row("SELECT start_tree FROM collab_requests WHERE id = ?1", [id], |r| r.get(0)))
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_engine_presses_no_enter_on_a_question_that_follows_the_text() {
    // Time for the question to come up before Enter, however slow the machine.
    let timing = Timing { enter_delay: Duration::from_secs(2), ..fast() };
    let t = T::with_timing(Store::open_in_memory().unwrap(), timing);
    let (_ws, place, dir) = repo(&t);
    let me = assistant(&t).await;
    with_cli(&t, "claude", ASKS_WHEN_TYPED_INTO);
    let row = ctl::<CtlDelegate>(&t, me, work(&place, Tool::Claude, "first task")).await.unwrap();
    let worker = session_of(&t, &row.session);
    let (id, text) = typed_task(&t, worker.id).await;
    let typed = format!("\x1b[200~{text}\x1b[201~");
    // The parent's wait ends with it.
    let wait = t.call::<CollabWait>(WaitFor { id, timeout_secs: 10 });
    let waited = tokio::time::timeout(Duration::from_secs(20), wait).await.expect("the wait ends").unwrap();
    assert!(!waited.timed_out, "{:?}", waited.request.status);
    let failed = waited.request;
    assert_eq!(failed.status, ReqStatus::Failed);
    let reason = failed.reason.clone().unwrap_or_default();
    assert!(reason.contains("입력줄") && reason.contains(NOT_FOLLOWED), "{reason}");
    assert!(!reason.contains("SCREEN-WORDS"), "{reason}");
    assert_eq!((waited.answer, failed.delivered_at), (None, None));
    assert_eq!(got(&dir), typed, "the text, and no Enter");
    // Never typed again, and nothing more is made of it.
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(got(&dir), typed);
    let still = work_of(&t, worker.id).await;
    assert_eq!((still.status, still.reason), (ReqStatus::Failed, failed.reason));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_engine_presses_no_enter_after_the_person_began_to_type() {
    let timing = Timing { enter_delay: Duration::from_secs(2), ..fast() };
    let t = T::with_timing(Store::open_in_memory().unwrap(), timing);
    let (_ws, place, dir) = repo(&t);
    let me = assistant(&t).await;
    with_cli(&t, "claude", &keeps(true));
    let row = ctl::<CtlDelegate>(&t, me, work(&place, Tool::Claude, "first task")).await.unwrap();
    let worker = session_of(&t, &row.session);
    let (id, text) = typed_task(&t, worker.id).await;
    let typed = format!("\x1b[200~{text}\x1b[201~");
    let person = person_at(&t, worker.id).await;
    soon("the paste", || got(&dir) == typed).await;
    types(&t, &person, worker.id, "x");
    let failed = t.until(id, "the end of it", |r| r.status != ReqStatus::Queued).await;
    assert_eq!(failed.status, ReqStatus::Failed, "{:?}", failed.reason);
    assert!(failed.reason.as_deref().unwrap_or("").contains(NOT_FOLLOWED), "{:?}", failed.reason);
    a_moment().await;
    assert_eq!(got(&dir), format!("{typed}x"), "no Enter behind what the person typed");
    // The person deletes the line, and the worker is free for the next task.
    types(&t, &person, worker.id, "\x15");
    let next = follow_up(&t, me, &worker, "next task").await;
    arrives(&dir, &format!("{typed}x\x15{}", pasted(&delivery_text(&next, true)))).await;
}

/// A key of any kind after the paste keeps Enter back, and the text left there is not typed after.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_engine_presses_no_enter_after_any_key_of_the_person() {
    let timing = Timing { enter_delay: Duration::from_secs(2), ..fast() };
    let t = T::with_timing(Store::open_in_memory().unwrap(), timing);
    let (_ws, place, dir) = repo(&t);
    let me = assistant(&t).await;
    with_cli(&t, "claude", &keeps(true));
    let row = ctl::<CtlDelegate>(&t, me, work(&place, Tool::Claude, "first task")).await.unwrap();
    let worker = session_of(&t, &row.session);
    let (id, text) = typed_task(&t, worker.id).await;
    let person = person_at(&t, worker.id).await;
    soon("the paste", || got(&dir).ends_with("\x1b[201~")).await;
    types(&t, &person, worker.id, "\x1b[D");
    let failed = t.until(id, "the end of it", |r| r.status != ReqStatus::Queued).await;
    assert_eq!(failed.status, ReqStatus::Failed, "{:?}", failed.reason);
    let next = follow_up(&t, me, &worker, "next task").await;
    let waits = t.until(next.id, "held back", |r| r.reason.as_deref().unwrap_or("").contains("입력")).await;
    assert_eq!(waits.status, ReqStatus::Queued);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(got(&dir), format!("\x1b[200~{text}\x1b[201~\x1b[D"), "no Enter, and nothing behind it");
}

/// A delegation's text typed into its worker, with the person's window at that worker: the
/// folder its CLI keeps what it gets in, the request, and the text.
async fn pasted_with_the_person_there(t: &T) -> (PathBuf, Arc<Client>, SessionId, RequestId, String) {
    let (_ws, place, dir) = repo(t);
    let me = assistant(t).await;
    with_cli(t, "claude", &keeps(true));
    let row = ctl::<CtlDelegate>(t, me, work(&place, Tool::Claude, "first task")).await.unwrap();
    let worker = session_of(t, &row.session);
    let (id, text) = typed_task(t, worker.id).await;
    let person = person_at(t, worker.id).await;
    soon("the paste", || got(&dir).ends_with("\x1b[201~")).await;
    (dir, person, worker.id, id, text)
}

/// A terminal that gains or loses focus says so (`ESC [ I`, `ESC [ O`), as when the person clicks
/// into the worker. That changes nothing in the input line, so Enter still follows the text.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_engine_presses_enter_after_a_focus_report() {
    let timing = Timing { enter_delay: Duration::from_secs(2), ..fast() };
    let t = T::with_timing(Store::open_in_memory().unwrap(), timing);
    let (dir, person, worker, id, text) = pasted_with_the_person_there(&t).await;
    types(&t, &person, worker, "\x1b[I");
    types(&t, &person, worker, "\x1b[O");
    let sent = t.until(id, "delivered", |r| r.status != ReqStatus::Queued).await;
    assert_eq!(sent.status, ReqStatus::Delivered, "{:?}", sent.reason);
    arrives(&dir, &format!("\x1b[200~{text}\x1b[201~\x1b[I\x1b[O\r")).await;
}

/// A mouse report is no focus report: a click can act inside a CLI's screen. It keeps Enter back
/// as a key does, and so does a focus report that comes with anything else in the same input.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_engine_presses_no_enter_after_a_mouse_report_or_a_focus_report_with_more() {
    for input in ["\x1b[<0;10;5M\x1b[<0;10;5m", "\x1b[I\x1b[<0;10;5M", "\x1b[Ix"] {
        let timing = Timing { enter_delay: Duration::from_secs(2), ..fast() };
        let t = T::with_timing(Store::open_in_memory().unwrap(), timing);
        let (dir, person, worker, id, text) = pasted_with_the_person_there(&t).await;
        types(&t, &person, worker, input);
        let failed = t.until(id, "the end of it", |r| r.status != ReqStatus::Queued).await;
        assert_eq!(failed.status, ReqStatus::Failed, "{input:?}: {:?}", failed.reason);
        a_moment().await;
        assert_eq!(got(&dir), format!("\x1b[200~{text}\x1b[201~{input}"), "{input:?}: no Enter");
    }
}

/// What the person sends by hand after a refused Enter is theirs: neither the end of that turn,
/// nor its answer, nor a report is taken for the work.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_task_the_person_sends_by_hand_stays_failed() {
    let timing = Timing { enter_delay: Duration::from_secs(2), ..fast() };
    let t = T::with_timing(Store::open_in_memory().unwrap(), timing);
    let (_ws, place, dir) = repo(&t);
    let me = assistant(&t).await;
    with_cli(&t, "claude", &keeps(true));
    let row = ctl::<CtlDelegate>(&t, me, work(&place, Tool::Claude, "first task")).await.unwrap();
    let worker = session_of(&t, &row.session);
    let (first, text) = typed_task(&t, worker.id).await;
    let second = follow_up(&t, me, &worker, "second task").await;
    let person = person_at(&t, worker.id).await;
    arrives(&dir, &pasted(&text)).await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    say(&dir, &format!("first answer\r\n{BOX}"));
    t.until(first, "the first answer", |r| r.status == ReqStatus::Done).await;
    // The second one goes in, and the person types before Enter.
    let typed = format!("{}\x1b[200~{}\x1b[201~", pasted(&text), delivery_text(&second, true));
    soon("the second paste", || got(&dir) == typed).await;
    types(&t, &person, worker.id, "x");
    let failed = t.until(second.id, "the end of it", |r| r.status != ReqStatus::Queued).await;
    assert_eq!(failed.status, ReqStatus::Failed, "{:?}", failed.reason);
    // The person sends it, and the CLI answers and ends its turn.
    types(&t, &person, worker.id, "\r");
    tokio::time::sleep(Duration::from_millis(800)).await;
    say(&dir, &format!("second answer\r\n{BOX}"));
    answers(&t, worker.id, "second answer");
    tokio::time::sleep(Duration::from_secs(3)).await;
    let view = t.call::<CollabGet>(ById { id: second.id }).await.unwrap();
    assert_eq!((view.request.status, &view.request.reason), (ReqStatus::Failed, &failed.reason));
    assert_eq!((view.answer, view.request.delivered_at), (None, None));
    let w = t.call::<CollabWait>(WaitFor { id: second.id, timeout_secs: 5 }).await.unwrap();
    assert!(!w.timed_out && w.answer.is_none(), "{w:?}");
    // Its report finds no work: not the failed one, and not the one before.
    let rep =
        Report { worker_id: worker.id, summary: "second done".into(), files: vec![], checks: vec![], not_done: vec![] };
    let e = t.call_as::<CollabReport>(Some(worker.id), rep).await.unwrap_err();
    assert_eq!(e.code, codes::NOT_FOUND, "{}", e.message);
    let first = t.call::<CollabGet>(ById { id: first }).await.unwrap().request;
    assert_eq!(first.status, ReqStatus::Done);
    assert!(first.result.and_then(|r| r.summary).is_none_or(|s| s != "second done"));
}

/// Record for `id` an answer and the end of its turn, as its CLI's transcript would.
fn answers(t: &T, id: SessionId, text: &str) {
    let at = runwick_host::store::ts_to_sql(&runwick_core::now());
    t.host
        .store
        .with(|c| {
            c.execute(
                "INSERT INTO messages (id, session_id, project_id, workspace_id, provider_msg_id, seq, role, text, at, collected_at)
                 SELECT ?2, id, project_id, workspace_id, 'answer', 1, 'assistant', ?3, ?4, ?4 FROM sessions WHERE id = ?1",
                rusqlite::params![id, uuid::Uuid::now_v7(), text, at],
            )
        })
        .unwrap();
    turn_ends(t, id);
}

/// A line the person left unsent goes with the run: started again, the worker takes its next task.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_line_left_unsent_ends_with_the_run() {
    let t = T::new();
    let (_ws, place, dir) = repo(&t);
    let me = assistant(&t).await;
    with_cli(&t, "claude", &keeps(true));
    let row = ctl::<CtlDelegate>(&t, me, work(&place, Tool::Claude, "first task")).await.unwrap();
    let worker = session_of(&t, &row.session);
    let (first, text) = typed_task(&t, worker.id).await;
    arrives(&dir, &pasted(&text)).await;
    let person = person_at(&t, worker.id).await;
    types(&t, &person, worker.id, "half a line");
    let next = follow_up(&t, me, &worker, "next task").await;
    end(&t, worker.id).await;
    t.until(first, "the end of the run", |r| r.status == ReqStatus::Failed).await;
    t.call::<SessionsRestart>(Restart { id: worker.id, resume: false, cols: 100, rows: 30 }).await.unwrap();
    arrives(&dir, &pasted(&delivery_text(&next, true))).await;
}

/// [`KEEPS`]'s box, and the CLI ends with the first byte it gets.
const ENDS_WHEN_TYPED_INTO: &str = "#!/bin/sh
stty raw -echo 2>/dev/null
printf '\\033[?2004h────────────────────\\r\\n❯ \\r\\n────────────────────\\r\\n'
dd bs=1 count=1 2>/dev/null > input
";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_that_ends_before_enter_fails_its_task() {
    let timing = Timing { enter_delay: Duration::from_secs(2), ..fast() };
    let t = T::with_timing(Store::open_in_memory().unwrap(), timing);
    let (_ws, place, _dir) = repo(&t);
    let me = assistant(&t).await;
    with_cli(&t, "claude", ENDS_WHEN_TYPED_INTO);
    let row = ctl::<CtlDelegate>(&t, me, work(&place, Tool::Claude, "first task")).await.unwrap();
    let worker = session_of(&t, &row.session);
    let (id, _) = typed_task(&t, worker.id).await;
    let failed = t.until(id, "the end of it", |r| r.status != ReqStatus::Queued).await;
    assert_eq!(failed.status, ReqStatus::Failed, "{:?}", failed.reason);
    let reason = failed.reason.unwrap_or_default();
    assert!(reason.contains("입력하는 사이에") && reason.contains(NOT_FOLLOWED), "{reason}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_task_of_several_lines_waits_for_a_cli_that_takes_it_whole() {
    let t = T::new();
    let (_ws, place, dir) = repo(&t);
    let me = assistant(&t).await;
    with_cli(&t, "claude", &keeps(false));
    let row = ctl::<CtlDelegate>(&t, me, work(&place, Tool::Claude, "first line\nsecond line")).await.unwrap();
    let worker = session_of(&t, &row.session);
    let (id, text) = typed_task(&t, worker.id).await;
    let held = t.until(id, "held back", |r| r.reason.as_deref().unwrap_or("").contains("여러 줄")).await;
    assert_eq!(held.status, ReqStatus::Queued);
    a_moment().await;
    assert_eq!(got(&dir), "", "not a byte, and no line of it");
    // Held back before git looks at the folder: no start of it is kept, on no look.
    assert_eq!(start_tree(&t, id), None);
    // The CLI turns bracketed paste on: the task goes in as it is.
    say(&dir, &format!("\x1b[?2004h{BOX}"));
    arrives(&dir, &pasted(&text)).await;
    assert!(start_tree(&t, id).is_some());
}
