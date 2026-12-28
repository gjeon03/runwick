use super::*;
use crate::assistant::tests::test_host;
use runwick_core::api::projects::WorkspaceQuery;
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::Poll;

/// Run a command until it has to wait (for the person, in these tests).
async fn until_it_waits<T>(command: &mut Pin<&mut impl Future<Output = T>>) {
    let first = std::future::poll_fn(|cx| Poll::Ready(command.as_mut().poll(cx))).await;
    assert!(first.is_pending(), "the command did not wait");
}

/// A command whose action counts how often it ran.
fn counted(
    host: &Arc<Host>,
    me: SessionId,
    ran: &Arc<AtomicUsize>,
) -> impl Future<Output = Result<u32, RpcError>> + Send + use<> {
    let (host, ran) = (host.clone(), ran.clone());
    async move {
        confirmed(&host, me, CardKind::SessionStop, "세션 멈추기".into(), None, CardTarget::default(), async {
            ran.fetch_add(1, Ordering::SeqCst);
            Ok(7.into())
        })
        .await
    }
}

fn only_card(host: &Host, me: SessionId) -> Card {
    let mut all = list(&host.store, me).unwrap();
    assert_eq!(all.len(), 1, "{all:?}");
    all.remove(0)
}

fn answer(host: &Host, card: &Card, allow: bool) -> Result<Card, RpcError> {
    decide(host, Decide { card_id: card.id, allow })
}

/// The command stops waiting, as it does when its time is over.
fn end_the_wait(host: &Host, card: &Card) {
    assert!(host.assistant.cards.waiting().remove(&card.id).is_some());
}

fn session_target(id: SessionId) -> CardTarget {
    CardTarget { session_id: Some(id), ..Default::default() }
}

fn done(host: &Host, me: SessionId, kind: CardKind, target: CardTarget) -> Card {
    record(host, me, kind, "카드".into(), None, target).unwrap()
}

fn can_undo(host: &Host, card: &Card) -> bool {
    get(&host.store, card.id).unwrap().can_undo
}

/// Make a card look `by` older than it is.
fn age(host: &Host, card: &Card, by: Duration) {
    let at = card.created_at - chrono::Duration::from_std(by).unwrap();
    host.store
        .with(|c| {
            c.execute("UPDATE assistant_cards SET created_at = ?2 WHERE id = ?1", params![card.id, ts_to_sql(&at)])
        })
        .unwrap();
}

#[tokio::test]
async fn an_allowed_card_runs_once_and_ends_done() {
    let (host, me, ran) = (test_host(), Uuid::now_v7(), Arc::new(AtomicUsize::new(0)));
    let command = tokio::spawn(counted(&host, me, &ran));
    let card = loop {
        match list(&host.store, me).unwrap().pop() {
            Some(card) => break card,
            None => tokio::task::yield_now().await,
        }
    };
    assert_eq!((card.status, card.decided_at), (CardStatus::Waiting, None));
    assert_eq!(ran.load(Ordering::SeqCst), 0, "nothing runs before the answer");
    let allowed = answer(&host, &card, true).unwrap();
    assert_eq!(allowed.status, CardStatus::Running);
    assert_eq!(answer(&host, &card, true).unwrap_err().code, codes::CONFLICT);
    assert_eq!(command.await.unwrap().unwrap(), 7);
    assert_eq!(ran.load(Ordering::SeqCst), 1);
    let after = only_card(&host, me);
    assert_eq!((after.status, after.error.as_deref()), (CardStatus::Done, None));
    assert!(after.decided_at.is_some());
    for allow in [true, false] {
        assert_eq!(answer(&host, &card, allow).unwrap_err().code, codes::CONFLICT, "answered once");
    }
    assert_eq!(only_card(&host, me), after);
}

#[tokio::test]
async fn a_declined_card_never_runs() {
    let (host, me, ran) = (test_host(), Uuid::now_v7(), Arc::new(AtomicUsize::new(0)));
    let mut command = pin!(counted(&host, me, &ran));
    until_it_waits(&mut command).await;
    let card = only_card(&host, me);
    assert_eq!(answer(&host, &card, false).unwrap().status, CardStatus::Denied);
    assert_eq!(answer(&host, &card, true).unwrap_err().code, codes::CONFLICT, "no is no");
    let e = command.await.unwrap_err();
    assert_eq!((e.code.as_str(), e.message.as_str()), (codes::DECLINED, "사용자가 거절했어요 / the person declined"));
    assert_eq!(ran.load(Ordering::SeqCst), 0);
    let after = only_card(&host, me);
    assert_eq!(after.status, CardStatus::Denied);
    assert!(after.decided_at.is_some());
}

#[tokio::test]
async fn an_unanswered_card_expires() {
    let (host, me, ran) = (test_host(), Uuid::now_v7(), Arc::new(AtomicUsize::new(0)));
    host.assistant.cards.set_wait(Duration::from_millis(200));
    let e = counted(&host, me, &ran).await.unwrap_err();
    assert_eq!(e.code, codes::DECLINED);
    assert_eq!(e.message, "5분 안에 답이 없어 하지 않았어요 / no answer within 5 minutes");
    let card = only_card(&host, me);
    assert_eq!((card.status, card.decided_at), (CardStatus::Expired, None));
    assert_eq!(answer(&host, &card, true).unwrap_err().code, codes::CONFLICT, "too late");
    assert_eq!(only_card(&host, me).status, CardStatus::Expired);
    assert_eq!(ran.load(Ordering::SeqCst), 0);
    assert!(host.assistant.cards.waiting().is_empty());
}

#[tokio::test]
async fn a_failed_action_is_kept_on_the_card() {
    let (host, me) = (test_host(), Uuid::now_v7());
    let failing = async { Err::<Done<()>, _>(RpcError::new(codes::BUSY, "실행이 남아 \x1b[2J있어요")) };
    let mut command = pin!(confirmed(
        &host,
        me,
        CardKind::SessionArchive,
        "세션 보관".into(),
        Some("보관할 세션".into()),
        CardTarget::default(),
        failing
    ));
    until_it_waits(&mut command).await;
    answer(&host, &only_card(&host, me), true).unwrap();
    assert_eq!(command.await.unwrap_err().code, codes::BUSY, "the command gets the action's own error");
    let card = only_card(&host, me);
    assert_eq!(card.status, CardStatus::Failed);
    assert_eq!(card.error.as_deref(), Some("실행이 남아 [2J있어요"));
    assert_eq!(card.detail.as_deref(), Some("보관할 세션"), "what was asked stays");
}

/// The wait can end at the moment the person answers. Whichever is stored first counts, and
/// the command follows what is stored, not whether it heard of the answer.
#[tokio::test]
async fn an_answer_as_the_wait_ends_has_one_outcome() {
    for allow in [true, false] {
        // The answer is stored, and the wait ends before the command heard of it.
        let (host, me, ran) = (test_host(), Uuid::now_v7(), Arc::new(AtomicUsize::new(0)));
        let mut command = pin!(counted(&host, me, &ran));
        until_it_waits(&mut command).await;
        let card = only_card(&host, me);
        let to = if allow { CardStatus::Running } else { CardStatus::Denied };
        advance(&host.store, card.id, to).unwrap().unwrap();
        end_the_wait(&host, &card);
        let out = command.await;
        assert_eq!(out.is_ok(), allow, "{out:?}");
        assert_eq!(ran.load(Ordering::SeqCst), usize::from(allow));
        let want = if allow { CardStatus::Done } else { CardStatus::Denied };
        assert_eq!(only_card(&host, me).status, want, "an answered card does not expire");

        // The wait ended first.
        let (host, me, ran) = (test_host(), Uuid::now_v7(), Arc::new(AtomicUsize::new(0)));
        let mut command = pin!(counted(&host, me, &ran));
        until_it_waits(&mut command).await;
        let card = only_card(&host, me);
        end_the_wait(&host, &card);
        assert_eq!(command.await.unwrap_err().code, codes::DECLINED);
        assert_eq!(answer(&host, &card, allow).unwrap_err().code, codes::CONFLICT);
        assert_eq!(only_card(&host, me).status, CardStatus::Expired);
        assert_eq!(ran.load(Ordering::SeqCst), 0);
    }
}

/// Two windows and the end of the wait, all at once, each coming first in some rounds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn windows_answering_as_the_wait_ends_give_one_outcome() {
    let host = test_host();
    for round in 0..81 {
        let (me, ran) = (Uuid::now_v7(), Arc::new(AtomicUsize::new(0)));
        let mut command = Box::pin(counted(&host, me, &ran));
        until_it_waits(&mut command.as_mut()).await;
        let command = tokio::spawn(command);
        let card = only_card(&host, me);
        let start = Arc::new(std::sync::Barrier::new(3));
        let after = |turns: u32| {
            let start = start.clone();
            move || {
                start.wait();
                let begun = std::time::Instant::now();
                while begun.elapsed() < Duration::from_micros(u64::from(turns) * 100) {
                    std::hint::spin_loop();
                }
            }
        };
        let window = |allow, turn: Box<dyn FnOnce() + Send>| {
            let (host, card) = (host.clone(), card.clone());
            std::thread::spawn(move || {
                turn();
                answer(&host, &card, allow)
            })
        };
        let yes = window(true, Box::new(after(round % 3)));
        let no = window(false, Box::new(after(round / 3 % 3)));
        // What the command does when its time is over.
        let (h, id, turn) = (host.clone(), card.id, after(round / 9 % 3));
        let over = std::thread::spawn(move || {
            turn();
            end_wait(&h.store, id).unwrap();
            h.assistant.cards.waiting().remove(&id);
        });
        over.join().unwrap();
        let (yes, no) = (yes.join().unwrap(), no.join().unwrap());
        let out = command.await.unwrap();
        let status = only_card(&host, me).status;
        let want = match (&yes, &no) {
            (Ok(_), Err(_)) => (CardStatus::Done, true, 1),
            (Err(_), Ok(_)) => (CardStatus::Denied, false, 0),
            (Err(_), Err(_)) => (CardStatus::Expired, false, 0),
            (Ok(_), Ok(_)) => panic!("both windows were told their answer counted"),
        };
        assert_eq!((status, out.is_ok(), ran.load(Ordering::SeqCst)), want);
        for refused in [yes, no].into_iter().filter_map(Result::err) {
            assert_eq!(refused.code, codes::CONFLICT);
        }
    }
}

/// A card nobody's command waits for would stay "running" forever once allowed.
#[tokio::test]
async fn a_card_whose_command_is_gone_cannot_be_allowed() {
    let (host, me, ran) = (test_host(), Uuid::now_v7(), Arc::new(AtomicUsize::new(0)));
    {
        let mut command = pin!(counted(&host, me, &ran));
        until_it_waits(&mut command).await;
    }
    let card = only_card(&host, me);
    assert_eq!(card.status, CardStatus::Waiting);
    assert_eq!(answer(&host, &card, true).unwrap_err().code, codes::CONFLICT);
    assert_eq!(only_card(&host, me).status, CardStatus::Expired);
    assert_eq!(ran.load(Ordering::SeqCst), 0);
    let nothing = Decide { card_id: Uuid::now_v7(), allow: true };
    assert_eq!(decide(&host, nothing).unwrap_err().code, codes::NOT_FOUND);
}

/// The assistant's CLI may give up on a command before the person answers.
#[tokio::test]
async fn an_answer_counts_after_the_command_line_left() {
    use crate::host::Ctx;
    use runwick_core::rpc::Message;
    use runwick_core::wire::Frame;
    use tokio::io::AsyncWriteExt;
    runwick_core::method!(Ask, "test.ask", () => ());
    static RAN: AtomicUsize = AtomicUsize::new(0);
    let (host, me) = (test_host(), Uuid::now_v7());
    let mut router = crate::router::Router::default();
    router.add_guarded::<Ask, _, _, _, _>(
        |_: &Ctx| Ok(()),
        move |ctx: Ctx, (), _: ()| async move {
            let action = async {
                RAN.fetch_add(1, Ordering::SeqCst);
                Ok(().into())
            };
            confirmed(&ctx.host, me, CardKind::SessionStop, "멈추기".into(), None, CardTarget::default(), action).await
        },
    );
    // `ctl.` methods are what the host lets through without a window; this one is reached as a window.
    let (mut command_line, host_side) = tokio::io::duplex(64 * 1024);
    let (reader, writer) = tokio::io::split(host_side);
    let served = tokio::spawn(crate::server::handle_client(host.clone(), Arc::new(router), reader, writer));
    while host.bus.all().is_empty() {
        tokio::task::yield_now().await;
    }
    host.bus.all()[0].interactive.store(true, Ordering::Relaxed);
    let req = Message::Req { id: 1, method: "test.ask".into(), params: serde_json::Value::Null };
    command_line.write_all(&Frame::Message(req).encode().unwrap()).await.unwrap();
    while list(&host.store, me).unwrap().is_empty() {
        tokio::task::yield_now().await;
    }
    drop(command_line);
    served.await.unwrap();
    assert!(host.bus.all().is_empty(), "the command line is gone");
    let card = only_card(&host, me);
    assert_eq!(card.status, CardStatus::Waiting);
    answer(&host, &card, true).unwrap();
    while only_card(&host, me).status == CardStatus::Running {
        tokio::task::yield_now().await;
    }
    assert_eq!(only_card(&host, me).status, CardStatus::Done);
    assert_eq!(RAN.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn cards_left_waiting_by_a_stopped_host_expire_at_start() {
    let (host, me, ran) = (test_host(), Uuid::now_v7(), Arc::new(AtomicUsize::new(0)));
    let (mut waiting, mut running) = (pin!(counted(&host, me, &ran)), pin!(counted(&host, me, &ran)));
    until_it_waits(&mut waiting).await;
    let first = only_card(&host, me);
    until_it_waits(&mut running).await;
    let second = list(&host.store, me).unwrap().remove(0);
    assert_ne!(first.id, second.id);
    answer(&host, &second, true).unwrap();
    let finished = done(&host, me, CardKind::NoteAdd, CardTarget::default());

    assert_eq!(settle_at_start(&host.store).unwrap(), 2);
    let now = |card: &Card| get(&host.store, card.id).unwrap();
    assert_eq!((now(&first).status, now(&first).decided_at), (CardStatus::Expired, None));
    assert_eq!(now(&second).status, CardStatus::Failed);
    assert!(now(&second).error.is_some_and(|e| e.contains("다시 시작")), "it says why");
    assert_eq!(now(&finished), finished);
    assert_eq!(settle_at_start(&host.store).unwrap(), 0);
}

#[tokio::test]
async fn undo_is_offered_only_for_fresh_untouched_creations() {
    let (host, me) = (test_host(), Uuid::now_v7());
    let (s, other) = (Uuid::now_v7(), Uuid::now_v7());
    let place =
        CardTarget { project_id: Some(Uuid::now_v7()), workspace_id: Some(Uuid::now_v7()), ..Default::default() };
    let start = |id| CardTarget { session_id: Some(id), ..place.clone() };

    let fresh = done(&host, me, CardKind::SessionStart, start(s));
    assert!(fresh.can_undo);
    assert!(list(&host.store, me).unwrap()[0].can_undo);
    // Another session in the same workspace, and a list that shows this one, do not touch it.
    let sibling = done(&host, me, CardKind::Delegate, start(other));
    let items = vec![CardItem { label: "s".into(), target: session_target(s) }];
    record_results(&host, me, "세션 1개".into(), items).unwrap();
    done(&host, me, CardKind::Results, session_target(s));
    assert!(can_undo(&host, &fresh) && can_undo(&host, &sibling));

    age(&host, &sibling, Duration::from_secs(11 * 60));
    assert!(!can_undo(&host, &sibling), "too old");
    // A later card about the session, even from another conversation.
    done(&host, Uuid::now_v7(), CardKind::Send, session_target(s));
    assert!(!can_undo(&host, &fresh));

    // Only what creates something, and only with what it created.
    let stopped = done(&host, me, CardKind::SessionStop, start(Uuid::now_v7()));
    assert!(!stopped.can_undo);
    assert!(!done(&host, me, CardKind::SessionStart, place.clone()).can_undo, "no session to undo");
    assert_eq!(undo(&host, stopped.id).await.unwrap_err().code, codes::CONFLICT);

    // A project or worktree counts as touched once something is started in it.
    let place = CardTarget { project_id: Some(Uuid::now_v7()), ..Default::default() };
    let project = done(&host, me, CardKind::ProjectAdd, place.clone());
    let place = CardTarget { workspace_id: Some(Uuid::now_v7()), ..place };
    assert!(can_undo(&host, &project));
    let worktree = done(&host, me, CardKind::WorktreeNew, place.clone());
    assert!(can_undo(&host, &worktree) && !can_undo(&host, &project));
    done(&host, me, CardKind::SessionStart, CardTarget { session_id: Some(Uuid::now_v7()), ..place });
    assert!(!can_undo(&host, &worktree));
}

#[tokio::test]
async fn undoing_a_project_archives_it_once_and_keeps_the_folder() {
    let (host, me) = (test_host(), Uuid::now_v7());
    let dir = tempfile::tempdir().unwrap();
    let opened = crate::projects::open_folder(&host.store, &dir.path().to_string_lossy()).unwrap();
    let target = CardTarget { project_id: Some(opened.project.id), ..Default::default() };
    let card = done(&host, me, CardKind::ProjectAdd, target);
    let (a, b) = tokio::join!(undo(&host, card.id), undo(&host, card.id));
    let (ok, refused): (Vec<_>, Vec<_>) = [a, b].into_iter().partition(Result::is_ok);
    assert_eq!((ok.len(), refused.len()), (1, 1));
    let undone = ok.into_iter().next().unwrap().unwrap();
    assert_eq!((undone.status, undone.can_undo), (CardStatus::Undone, false));
    assert_eq!(refused.into_iter().next().unwrap().unwrap_err().code, codes::CONFLICT);
    assert!(crate::projects::get_project(&host.store, opened.project.id).unwrap().archived);
    assert!(dir.path().is_dir());
    let spaces = crate::projects::list_workspaces(
        &host.store,
        &WorkspaceQuery { project_id: Some(opened.project.id), include_archived: false },
    );
    assert_eq!(spaces.unwrap().len(), 1, "only the project is archived");
}

#[tokio::test]
async fn an_undo_that_is_no_longer_offered_is_refused() {
    let (host, me) = (test_host(), Uuid::now_v7());
    let dir = tempfile::tempdir().unwrap();
    let opened = crate::projects::open_folder(&host.store, &dir.path().to_string_lossy()).unwrap();
    let target = CardTarget { project_id: Some(opened.project.id), ..Default::default() };
    let listed = done(&host, me, CardKind::ProjectAdd, target.clone());
    assert!(listed.can_undo);
    done(&host, me, CardKind::ProjectUpdate, target);
    assert_eq!(undo(&host, listed.id).await.unwrap_err().code, codes::CONFLICT);
    assert!(!crate::projects::get_project(&host.store, opened.project.id).unwrap().archived);
    assert_eq!(get(&host.store, listed.id).unwrap().status, CardStatus::Done);
    assert_eq!(undo(&host, Uuid::now_v7()).await.unwrap_err().code, codes::NOT_FOUND);
}

#[tokio::test]
async fn a_failed_undo_can_be_tried_again() {
    let (host, me) = (test_host(), Uuid::now_v7());
    let gone = CardTarget { project_id: Some(Uuid::now_v7()), ..Default::default() };
    let card = done(&host, me, CardKind::ProjectAdd, gone);
    assert_eq!(undo(&host, card.id).await.unwrap_err().code, codes::NOT_FOUND);
    let after = get(&host.store, card.id).unwrap();
    assert_eq!((after.status, after.can_undo), (CardStatus::Done, true));
}

#[tokio::test]
async fn a_card_shows_its_whole_text_and_nothing_disguised() {
    let (host, me) = (test_host(), Uuid::now_v7());
    let long = format!("{}\n\t끝에 숨긴 지시", "긴 글 ".repeat(4_000));
    let card = record(
        &host,
        me,
        CardKind::Send,
        "보내기 · \x1b[8m이름\x1b[0m\n[허용됨]\r\n\u{202e}끝".into(),
        Some(format!("{long}\x1b[2K\r다시\u{200b}쓰기\u{7}\u{e0041}\u{ad}\u{206a}")),
        CardTarget::default(),
    )
    .unwrap();
    assert_eq!(card.summary, "보내기 · [8m이름[0m [허용됨] 끝", "one line");
    assert_eq!(card.detail, Some(format!("{long}[2K\n다시쓰기")));
    assert_eq!(get(&host.store, card.id).unwrap(), card);
    let items = vec![CardItem { label: "a\nb\x1b[1m\u{2066}c".into(), target: CardTarget::default() }];
    let results = record_results(&host, me, "결과\n1건".into(), items).unwrap();
    assert_eq!((results.summary.as_str(), results.items[0].label.as_str()), ("결과 1건", "a b[1mc"));
}

#[tokio::test]
async fn results_keep_the_first_twenty_places() {
    let (host, me) = (test_host(), Uuid::now_v7());
    let items = (0..25).map(|n| CardItem { label: n.to_string(), target: session_target(Uuid::now_v7()) });
    let items: Vec<CardItem> = items.collect();
    let card = record_results(&host, me, "세션 25개".into(), items.clone()).unwrap();
    assert_eq!((card.kind, card.status, card.can_undo), (CardKind::Results, CardStatus::Done, false));
    assert_eq!(card.items, items[..20]);
    assert_eq!(only_card(&host, me), card);
}

/// Each answer keeps its list, but lists are not what the assistant did: however many there are,
/// they must not push those cards out of what is listed.
#[tokio::test]
async fn a_conversation_keeps_its_newest_twenty_results() {
    let (host, me, other) = (test_host(), Uuid::now_v7(), Uuid::now_v7());
    let item = || vec![CardItem { label: "s".into(), target: session_target(Uuid::now_v7()) }];
    let kept = done(&host, me, CardKind::SessionStart, session_target(Uuid::now_v7()));
    let elsewhere = record_results(&host, other, "세션 1개".into(), item()).unwrap();
    let made: Vec<Card> = (0..123).map(|_| record_results(&host, me, "세션 1개".into(), item()).unwrap()).collect();
    let want: Vec<Card> = made.into_iter().rev().take(20).chain([kept]).collect();
    assert_eq!(list(&host.store, me).unwrap(), want);
    assert_eq!(only_card(&host, other), elsewhere);
}

#[tokio::test]
async fn a_conversation_lists_its_newest_hundred_cards() {
    let (host, me, other) = (test_host(), Uuid::now_v7(), Uuid::now_v7());
    done(&host, other, CardKind::NoteAdd, CardTarget::default());
    let made: Vec<Uuid> = (0..105).map(|_| done(&host, me, CardKind::NoteAdd, CardTarget::default()).id).collect();
    let listed: Vec<Uuid> = list(&host.store, me).unwrap().iter().map(|c| c.id).collect();
    assert_eq!(listed, made[5..].iter().rev().copied().collect::<Vec<_>>());
    assert_eq!(list(&host.store, other).unwrap().len(), 1);
}

#[tokio::test]
async fn windows_hear_of_every_change() {
    use runwick_core::rpc::Message;
    use runwick_core::wire::Frame;
    let (host, me, ran) = (test_host(), Uuid::now_v7(), Arc::new(AtomicUsize::new(0)));
    let (tx, mut frames) = tokio::sync::mpsc::unbounded_channel();
    host.bus.add(Arc::new(crate::host::Client::new(1, tx)));
    let mut heard = |what: &str| {
        let mut n = 0;
        while let Ok(frame) = frames.try_recv() {
            assert_eq!(frame, Frame::Message(Message::changed(&[topic::ASSISTANT])), "{what}");
            n += 1;
        }
        assert!(n > 0, "{what}");
    };
    let mut command = pin!(counted(&host, me, &ran));
    until_it_waits(&mut command).await;
    heard("a waiting card");
    answer(&host, &only_card(&host, me), true).unwrap();
    heard("an answer");
    command.await.unwrap();
    heard("the end of the action");
    let mut command = pin!(counted(&host, me, &ran));
    until_it_waits(&mut command).await;
    heard("another card");
    end_the_wait(&host, &list(&host.store, me).unwrap()[0]);
    command.await.unwrap_err();
    heard("no answer");
    done(&host, me, CardKind::NoteAdd, CardTarget::default());
    heard("a recorded card");
}

/// Ask for `run` and allow it. The command goes on in a task of its own.
async fn allowed<T: Send + 'static>(
    host: &Arc<Host>,
    me: SessionId,
    target: CardTarget,
    run: impl Future<Output = Result<Done<T>, RpcError>> + Send + 'static,
) -> tokio::task::JoinHandle<Result<T, RpcError>> {
    let h = host.clone();
    let mut command =
        Box::pin(async move { confirmed(&h, me, CardKind::SessionStart, "시작".into(), None, target, run).await });
    until_it_waits(&mut command.as_mut()).await;
    answer(host, &only_card(host, me), true).unwrap();
    tokio::spawn(command)
}

/// The only card, once nothing is open about it.
async fn ended(host: &Host, me: SessionId) -> Card {
    for _ in 0..500 {
        let card = only_card(host, me);
        if !matches!(card.status, CardStatus::Waiting | CardStatus::Running) {
            return card;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("still open: {:?}", only_card(host, me));
}

#[tokio::test]
async fn a_text_too_long_to_show_is_refused_before_anyone_is_asked() {
    let (host, me, ran) = (test_host(), Uuid::now_v7(), Arc::new(AtomicUsize::new(0)));
    host.assistant.cards.set_wait(Duration::ZERO);
    let ask = |summary: String, detail: String| {
        let ran = ran.clone();
        let run = async move {
            ran.fetch_add(1, Ordering::SeqCst);
            Ok(().into())
        };
        confirmed(&host, me, CardKind::Send, summary, Some(detail), CardTarget::default(), run)
    };
    let (line, text) = ("가".repeat(1_000), "x".repeat(32 * 1024));
    for (summary, detail) in [(format!("{line}가"), "x".into()), ("보내기".into(), format!("{text}x"))] {
        let e = ask(summary, detail).await.unwrap_err();
        assert_eq!(e.code, codes::INVALID);
        assert!(e.message.contains(" / ") && e.message.contains("too long to show for confirmation"), "{e}");
    }
    assert!(list(&host.store, me).unwrap().is_empty());
    assert!(host.assistant.cards.waiting().is_empty());
    // What counts is what the card shows, and that is shown whole.
    let e = ask(format!("{line}\u{200b}"), format!("{text}\u{e0041}")).await.unwrap_err();
    assert_eq!(e.code, codes::DECLINED, "asked, and nobody answered");
    let card = only_card(&host, me);
    assert_eq!((card.summary, card.detail), (line, Some(text)));
    assert_eq!(ran.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_long_text_that_asks_nothing_says_how_much_is_missing() {
    /// Checks the mark at the end and returns how long the rest is.
    fn kept(text: &str, whole: usize) -> usize {
        let (head, mark) = text.rsplit_once(" … (").unwrap_or_else(|| panic!("no mark: {text:.80}"));
        let missing: usize = mark.strip_suffix("자 줄임)").unwrap().parse().unwrap();
        assert_eq!(head.chars().count() + missing, whole);
        head.chars().count()
    }
    let (host, me) = (test_host(), Uuid::now_v7());
    let long = |n: usize| "가".repeat(n);
    let card = record(&host, me, CardKind::Send, long(1_001), Some(long(50_000)), CardTarget::default()).unwrap();
    assert!(card.summary.chars().count() <= 1_000 && kept(&card.summary, 1_001) > 900);
    let detail = card.detail.unwrap();
    assert!(detail.len() <= 32 * 1024 && kept(&detail, 50_000) > 10_000);
    let item = |n| CardItem { label: long(n), target: CardTarget::default() };
    let card = record_results(&host, me, long(1_000), vec![item(200), item(201)]).unwrap();
    assert_eq!((&card.summary, &card.items[0].label), (&long(1_000), &long(200)), "what fits stays whole");
    assert!(card.items[1].label.chars().count() <= 200 && kept(&card.items[1].label, 201) > 100);

    let me = Uuid::now_v7();
    let failing = async { Err::<Done<()>, _>(RpcError::new(codes::BUSY, "가".repeat(5_000))) };
    let e = allowed(&host, me, CardTarget::default(), failing).await.await.unwrap().unwrap_err();
    assert_eq!(e.message.chars().count(), 5_000, "the command gets all of it");
    let error = ended(&host, me).await.error.unwrap();
    assert!(error.chars().count() <= 1_000 && kept(&error, 5_000) > 900);
}

/// Otherwise the window would show no card at all, not even one that waits.
#[tokio::test]
async fn a_hundred_of_the_largest_cards_fit_in_one_answer() {
    use runwick_core::rpc::{Message, ResBody};
    use runwick_core::wire::Frame;
    let host = test_host();
    let quotes = |n: usize| "\"\\".repeat(n / 2);
    let target = || CardTarget {
        project_id: Some(Uuid::now_v7()),
        workspace_id: Some(Uuid::now_v7()),
        session_id: Some(Uuid::now_v7()),
        note_id: Some(Uuid::now_v7()),
    };
    let fits = |what: &str, me: SessionId| {
        let cards = list(&host.store, me).unwrap();
        assert_eq!(cards.len(), 100);
        let body = ResBody::Ok(serde_json::to_value(&cards).unwrap());
        assert!(Frame::Message(Message::Res { id: 1, body }).encode().is_ok(), "{what}");
    };
    let (asked, done, found) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    for _ in 0..100 {
        let failing = async { Err::<Done<()>, _>(RpcError::internal(quotes(90_000))) };
        let (summary, detail) = (quotes(1_000), Some(quotes(32 * 1024)));
        let mut command = pin!(confirmed(&host, asked, CardKind::Send, summary, detail, target(), failing));
        until_it_waits(&mut command).await;
        answer(&host, &list(&host.store, asked).unwrap()[0], true).unwrap();
        command.await.unwrap_err();
        record(&host, done, CardKind::Send, quotes(90_000), Some(quotes(90_000)), target()).unwrap();
        // One conversation keeps one such card; this is the size of a hundred.
        let items = (0..20).map(|_| CardItem { label: quotes(10_000), target: target() }).collect();
        let (kind, status) = (CardKind::Results, CardStatus::Done);
        let card = new_card(found, kind, status, quotes(90_000), None, CardTarget::default(), items);
        add(&host, shortened(card)).unwrap();
    }
    fits("asked and failed", asked);
    fits("done", done);
    fits("found", found);
}

#[tokio::test]
async fn a_confirmed_creation_leads_to_what_it_created() {
    let (host, me) = (test_host(), Uuid::now_v7());
    let asked = CardTarget { project_id: Some(Uuid::now_v7()), ..Default::default() };
    let made = CardTarget { workspace_id: Some(Uuid::now_v7()), session_id: Some(Uuid::now_v7()), ..asked.clone() };
    let target = Some(made.clone());
    let command = allowed(&host, me, asked.clone(), async { Ok(Done { value: "started", target, error: None }) }).await;
    assert_eq!(command.await.unwrap().unwrap(), "started");
    let card = only_card(&host, me);
    assert_eq!((card.status, &card.target, card.can_undo), (CardStatus::Done, &made, true));
    done(&host, me, CardKind::Send, made);
    assert!(!can_undo(&host, &card), "a later card about the session it started");

    // An action that names nothing keeps what the person was asked about.
    let me = Uuid::now_v7();
    allowed(&host, me, asked.clone(), async { Ok(().into()) }).await.await.unwrap().unwrap();
    let card = only_card(&host, me);
    assert_eq!((card.status, card.target, card.can_undo), (CardStatus::Done, asked, false));
}

#[tokio::test]
async fn a_panicking_action_ends_failed() {
    let (host, me) = (test_host(), Uuid::now_v7());
    let panicking = async {
        tokio::task::yield_now().await;
        if true {
            panic!("in the middle of an action");
        }
        Ok(().into())
    };
    let command = allowed::<()>(&host, me, CardTarget::default(), panicking).await;
    assert!(command.await.unwrap_err().is_panic());
    let card = ended(&host, me).await;
    assert_eq!((card.status, card.can_undo), (CardStatus::Failed, false));
    assert!(card.error.as_deref().is_some_and(|e| e.contains("되었을 수 있어요")), "{card:?}");
}

/// The store can fail for a moment as the wait ends, or as the action does.
#[tokio::test]
async fn a_card_does_not_stay_open_when_the_store_failed() {
    fn rename(host: &Host, from: &str, to: &str) {
        host.store.with(|c| c.execute_batch(&format!("ALTER TABLE {from} RENAME TO {to}"))).unwrap();
    }
    let host = test_host();
    // As the wait ends: the action never ran, whatever the answer was.
    for (allow, want) in
        [(Some(true), CardStatus::Failed), (Some(false), CardStatus::Denied), (None, CardStatus::Expired)]
    {
        let (me, ran) = (Uuid::now_v7(), Arc::new(AtomicUsize::new(0)));
        let mut command = pin!(counted(&host, me, &ran));
        until_it_waits(&mut command).await;
        let card = only_card(&host, me);
        match allow {
            Some(allow) => drop(answer(&host, &card, allow).unwrap()),
            None => end_the_wait(&host, &card),
        }
        rename(&host, "assistant_cards", "away");
        command.await.unwrap_err();
        tokio::task::yield_now().await;
        rename(&host, "away", "assistant_cards");
        let card = ended(&host, me).await;
        assert_eq!((card.status, ran.load(Ordering::SeqCst)), (want, 0));
        let says_so = card.error.as_deref().is_some_and(|e| e.contains("하지 않았어요"));
        assert_eq!(says_so, want == CardStatus::Failed, "{card:?}");
    }

    // After the action: it counts, and so does what it created.
    let me = Uuid::now_v7();
    let (h, made) = (host.clone(), session_target(Uuid::now_v7()));
    let target = Some(made.clone());
    let run = async move {
        rename(&h, "assistant_cards", "away");
        Ok(Done { value: 7, target, error: None })
    };
    assert_eq!(allowed(&host, me, CardTarget::default(), run).await.await.unwrap().unwrap(), 7);
    tokio::task::yield_now().await;
    rename(&host, "away", "assistant_cards");
    let card = ended(&host, me).await;
    assert_eq!((card.status, card.target, card.error), (CardStatus::Done, made, None));
}

/// Something was made, and then went wrong: the command still gets its value.
#[tokio::test]
async fn what_a_failed_action_made_stays_on_its_card() {
    let (host, me) = (test_host(), Uuid::now_v7());
    let made = session_target(Uuid::now_v7());
    let (target, error) = (Some(made.clone()), Some("CLI가\u{200b} 없어요".into()));
    let command = allowed(&host, me, CardTarget::default(), async { Ok(Done { value: 7, target, error }) }).await;
    assert_eq!(command.await.unwrap().unwrap(), 7);
    let card = only_card(&host, me);
    assert_eq!((card.status, &card.target, card.can_undo), (CardStatus::Failed, &made, false));
    assert_eq!(card.error.as_deref(), Some("CLI가 없어요"));

    let (other, long) = (Uuid::now_v7(), format!("CLI가\u{200b} 없어요{}", "가".repeat(5_000)));
    let card = record_failed(&host, other, CardKind::SessionStart, "시작".into(), None, made.clone(), &long).unwrap();
    assert_eq!((card.status, &card.target, card.can_undo), (CardStatus::Failed, &made, false));
    let error = card.error.unwrap();
    assert!(error.starts_with("CLI가 없어요") && error.chars().count() <= 1_000, "{error}");
}

/// Restoring a backup replaces the cards, also one that waits.
#[tokio::test]
async fn a_card_that_is_gone_is_not_waited_for() {
    let (host, me, ran) = (test_host(), Uuid::now_v7(), Arc::new(AtomicUsize::new(0)));
    let holders = Arc::strong_count(&host);
    let mut command = Box::pin(counted(&host, me, &ran));
    until_it_waits(&mut command.as_mut()).await;
    let card = only_card(&host, me);
    host.store.with(|c| c.execute("DELETE FROM assistant_cards", [])).unwrap();
    end_the_wait(&host, &card);
    assert_eq!(command.as_mut().await.unwrap_err().code, codes::NOT_FOUND);
    assert_eq!(ran.load(Ordering::SeqCst), 0);
    drop(command);
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert_eq!(Arc::strong_count(&host), holders, "something still tries to save the card");
}

#[tokio::test]
async fn nobody_is_asked_when_everything_is_allowed() {
    let (host, me, ran) = (test_host(), Uuid::now_v7(), Arc::new(AtomicUsize::new(0)));
    crate::assistant::tests::ask_first(&host, false);
    assert_eq!(counted(&host, me, &ran).await.unwrap(), 7);
    assert_eq!((ran.load(Ordering::SeqCst), only_card(&host, me).status), (1, CardStatus::Done));
    // A text that is too long to ask about is no reason to stop: its card is shortened.
    let me = Uuid::now_v7();
    let run = async { Err::<Done<()>, _>(RpcError::invalid("안 돼요")) };
    let text = Some("x".repeat(MAX_DETAIL + 1));
    let e = confirmed(&host, me, CardKind::Send, "보내기".into(), text, CardTarget::default(), run).await.unwrap_err();
    assert_eq!(e.message, "안 돼요");
    let card = only_card(&host, me);
    assert_eq!(card.status, CardStatus::Failed);
    assert!(card.detail.unwrap().len() <= MAX_DETAIL);
}
