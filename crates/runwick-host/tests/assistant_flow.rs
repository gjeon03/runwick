//! The assistant session end to end against an in-process host with fake agent CLIs: where it
//! starts, which guidance it gets, and how a new conversation takes over open delegated work.

use runwick_core::api::assistant::*;
use runwick_core::api::collab::*;
use runwick_core::api::projects::ById;
use runwick_core::api::sessions::*;
use runwick_core::rpc::codes;
use std::time::Duration;

mod common;
use common::*;

const ASSISTANT_HEAD: &str = "You are the Runwick assistant";
const NORMAL_HEAD: &str = "You are running inside Runwick";

fn start(tool: Tool, inherit_from: Option<SessionId>) -> StartAssistant {
    StartAssistant { tool, inherit_from, cols: 100, rows: 30 }
}

fn delegate(parent: SessionId, tool: Tool, prompt: &str, key: &str) -> Delegate {
    Delegate {
        parent_id: Some(parent),
        workspace_id: None,
        tool,
        role: None,
        title: None,
        prompt: prompt.into(),
        split: None,
        key: Some(key.into()),
        source: Source::Agent,
        cols: 100,
        rows: 30,
    }
}

fn guidance_of(t: &T, info: &SessionInfo) -> Option<String> {
    t.host.sessions.guidance(&t.host, &info.session)
}

async fn request(t: &T, id: RequestId) -> Request {
    t.call::<CollabGet>(ById { id }).await.unwrap().request
}

async fn session(t: &T, id: SessionId) -> SessionInfo {
    t.call::<SessionsGet>(ById { id }).await.unwrap()
}

async fn set_guidance(t: &T, on: bool) {
    let mut s = t.call::<CollabSettingsGet>(()).await.unwrap();
    s.guidance = on;
    t.call::<CollabSettingsSet>(s).await.unwrap();
}

fn owned_by(t: &T, worker: SessionId) -> Option<SessionId> {
    t.host
        .store
        .with(|c| {
            use rusqlite::OptionalExtension;
            c.query_row("SELECT assistant_id FROM assistant_owned WHERE session_id = ?1", [worker], |r| r.get(0))
                .optional()
        })
        .unwrap()
}

fn mark_owned(t: &T, worker: SessionId, assistant: SessionId) {
    t.host
        .store
        .with(|c| {
            c.execute("INSERT INTO assistant_owned (session_id, assistant_id) VALUES (?1, ?2)", [worker, assistant])
        })
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn starting_the_assistant_runs_in_its_folder_with_its_guidance() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    // The collaboration setting that turns guidance off must not touch the assistant's text.
    set_guidance(&t, false).await;
    let a = t.call::<AssistantStart>(start(Tool::Claude, None)).await.unwrap();
    let folder = runwick_core::paths::assistant_dir().canonicalize().unwrap();
    assert_eq!(a.session.cwd, folder.to_string_lossy());
    assert_eq!(a.session.title, "비서 대화");
    assert_eq!(a.session.parent_id, None);
    let text = guidance_of(&t, &a).expect("the assistant always gets guidance");
    assert!(text.starts_with(ASSISTANT_HEAD), "{text}");
    assert!(text.contains(NORMAL_HEAD), "the collaboration guidance is part of it");

    // Another session of the same host is unchanged: nothing while guidance is off, the
    // collaboration text once it is on.
    let normal = runwick_host::sessions::start_session(
        t.host.clone(),
        StartSession {
            workspace_id: ws,
            tool: Tool::Claude,
            title: None,
            initial_prompt: None,
            parent_id: None,
            role: None,
            cols: 100,
            rows: 30,
        },
    )
    .await
    .unwrap();
    assert_eq!(guidance_of(&t, &normal), None);
    set_guidance(&t, true).await;
    let on = guidance_of(&t, &normal).unwrap();
    assert!(on.starts_with(NORMAL_HEAD) && !on.contains(ASSISTANT_HEAD));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_in_the_assistant_folder_gets_the_normal_guidance() {
    let t = T::new();
    let a = t.call::<AssistantStart>(start(Tool::Claude, None)).await.unwrap();
    let d = t.call::<CollabDelegate>(delegate(a.session.id, Tool::Claude, "do it", "k")).await.unwrap();
    assert_eq!(d.worker.session.project_id, a.session.project_id);
    let text = guidance_of(&t, &d.worker).unwrap();
    assert!(text.starts_with(NORMAL_HEAD) && !text.contains(ASSISTANT_HEAD), "{text}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_conversation_takes_over_open_work() {
    let t = T::new();
    let a = t.call::<AssistantStart>(start(Tool::Claude, None)).await.unwrap();
    let a_id = a.session.id;
    // One delegation that stays open (the deaf CLI never answers) and one that finishes.
    let open = t.call::<CollabDelegate>(delegate(a_id, Tool::Codex, "stay open", "open-key")).await.unwrap();
    let done = t.call::<CollabDelegate>(delegate(a_id, Tool::Claude, "finish", "done-key")).await.unwrap();
    t.until(done.request.id, "the finished delegation", |r| r.status == ReqStatus::Done).await;
    assert!(request(&t, open.request.id).await.status.is_open());
    mark_owned(&t, open.worker.session.id, a_id);
    mark_owned(&t, done.worker.session.id, a_id);

    let b = t.call::<AssistantStart>(start(Tool::Claude, Some(a_id))).await.unwrap();
    let b_id = b.session.id;
    assert_ne!(a_id, b_id);
    assert_eq!(request(&t, open.request.id).await.parent_id, Some(b_id));
    assert_eq!(request(&t, done.request.id).await.parent_id, Some(a_id), "finished work stays");
    assert_eq!(session(&t, open.worker.session.id).await.session.parent_id, Some(b_id));
    assert_eq!(owned_by(&t, open.worker.session.id), Some(b_id));
    assert_eq!(owned_by(&t, done.worker.session.id), Some(b_id), "ownership follows the conversation");
    // The old conversation keeps running and is not archived.
    let old = session(&t, a_id).await;
    assert!(!old.session.archived);
    assert!(old.live.is_some_and(|l| matches!(l.phase, Phase::Running | Phase::Starting)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn taking_over_keeps_the_persons_pause() {
    let t = T::new();
    let a = t.call::<AssistantStart>(start(Tool::Claude, None)).await.unwrap();
    let a_id = a.session.id;
    t.call::<CollabHold>(Hold { parent_id: a_id, held: true }).await.unwrap();
    let queued = t.call::<CollabDelegate>(delegate(a_id, Tool::Claude, "wait for me", "held-key")).await.unwrap();
    assert_eq!(queued.request.status, ReqStatus::Queued);

    let b = t.call::<AssistantStart>(start(Tool::Claude, Some(a_id))).await.unwrap();
    let held = t.call::<CollabOverview>(()).await.unwrap().held_parents;
    assert!(held.contains(&b.session.id), "the new conversation is paused too");
    assert!(held.contains(&a_id), "the old conversation keeps running, so it stays paused");
    // New work from the old conversation stays queued too.
    let later = t.call::<CollabDelegate>(delegate(a_id, Tool::Claude, "from the old one", "later-key")).await.unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    let r = request(&t, queued.request.id).await;
    assert_eq!(r.status, ReqStatus::Queued, "paused work does not start by itself");
    assert_eq!(r.parent_id, Some(b.session.id));
    assert_eq!(request(&t, later.request.id).await.status, ReqStatus::Queued);

    t.call::<CollabHold>(Hold { parent_id: b.session.id, held: false }).await.unwrap();
    t.until(queued.request.id, "delivery after release", |r| r.status != ReqStatus::Queued).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_assistant_list_is_newest_first_without_archived() {
    let t = T::new();
    let before = t.call::<AssistantGet>(()).await.unwrap();
    assert_eq!((before.project_id, before.workspace_id), (None, None), "reading never creates the project");
    assert!(before.conversations.is_empty());
    assert!(runwick_host::projects::list_projects(&t.host.store).unwrap().is_empty());

    let a = t.call::<AssistantStart>(start(Tool::Claude, None)).await.unwrap();
    let b = t.call::<AssistantStart>(start(Tool::Claude, None)).await.unwrap();
    let c = t.call::<AssistantStart>(start(Tool::Codex, None)).await.unwrap();
    // A worker the assistant delegated is not a conversation.
    t.call::<CollabDelegate>(delegate(a.session.id, Tool::Claude, "work", "w")).await.unwrap();
    t.call::<SessionsStop>(Stop { id: b.session.id, force: true }).await.unwrap();
    t.call::<SessionsUpdate>(SessionUpdate { id: b.session.id, archived: Some(true), ..Default::default() })
        .await
        .unwrap();

    let state = t.call::<AssistantGet>(()).await.unwrap();
    let ids: Vec<_> = state.conversations.iter().map(|i| i.session.id).collect();
    assert_eq!(ids, vec![c.session.id, a.session.id]);
    assert_eq!(state.project_id, Some(a.session.project_id));
    assert_eq!(state.workspace_id, Some(a.session.workspace_id));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_assistant_cannot_be_a_shell() {
    let t = T::new();
    let err = t.call::<AssistantStart>(start(Tool::Shell, None)).await.unwrap_err();
    assert_eq!(err.code, codes::INVALID);
    assert!(
        t.call::<SessionsList>(SessionQuery { include_hidden: true, ..Default::default() }).await.unwrap().is_empty()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_an_assistant_conversation_can_be_taken_over() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let plain = t.parent(ws).await;
    let a = t.call::<AssistantStart>(start(Tool::Claude, None)).await.unwrap();
    let worker = t.call::<CollabDelegate>(delegate(a.session.id, Tool::Claude, "work", "w")).await.unwrap().worker;
    let count = || async {
        t.call::<SessionsList>(SessionQuery { include_hidden: true, ..Default::default() }).await.unwrap().len()
    };
    let before = count().await;
    for source in [plain, worker.session.id] {
        let err = t.call::<AssistantStart>(start(Tool::Claude, Some(source))).await.unwrap_err();
        assert_eq!(err.code, codes::INVALID, "{source}");
    }
    let err = t.call::<AssistantStart>(start(Tool::Claude, Some(uuid::Uuid::now_v7()))).await.unwrap_err();
    assert_eq!(err.code, codes::INVALID);
    assert_eq!(count().await, before, "nothing was started");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_old_conversation_cannot_continue_a_worker_that_moved() {
    let t = T::new();
    let a = t.call::<AssistantStart>(start(Tool::Claude, None)).await.unwrap();
    let a_id = a.session.id;
    let d = t.call::<CollabDelegate>(delegate(a_id, Tool::Claude, "finish", "k")).await.unwrap();
    t.until(d.request.id, "done", |r| r.status == ReqStatus::Done).await;
    let retry = Retry { id: d.request.id, mode: RetryMode::Continue, note: None, cols: 100, rows: 30 };

    // A parent that still has its worker continues it.
    let again = t.call_as::<CollabRetry>(Some(a_id), retry.clone()).await.unwrap();
    t.until(again.request.id, "continued", |r| r.status == ReqStatus::Done).await;

    let b = t.call::<AssistantStart>(start(Tool::Claude, Some(a_id))).await.unwrap();
    assert_eq!(session(&t, d.worker.session.id).await.session.parent_id, Some(b.session.id));
    let count = || async {
        t.call::<CollabList>(RequestQuery { worker_id: Some(d.worker.session.id), ..Default::default() })
            .await
            .unwrap()
            .len()
    };
    let before = count().await;
    let err = t.call_as::<CollabRetry>(Some(a_id), retry).await.unwrap_err();
    assert_eq!(err.code, codes::DENIED, "{err:?}");
    assert_eq!(count().await, before, "the worker received nothing");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_moves_when_the_new_conversation_did_not_start() {
    let t = T::new();
    let a = t.call::<AssistantStart>(start(Tool::Claude, None)).await.unwrap();
    let a_id = a.session.id;
    t.call::<CollabHold>(Hold { parent_id: a_id, held: true }).await.unwrap();
    let open = t.call::<CollabDelegate>(delegate(a_id, Tool::Codex, "stay open", "k")).await.unwrap();
    mark_owned(&t, open.worker.session.id, a_id);
    // The CLIs are no longer on the run's PATH: the new conversation cannot start.
    t.host.sessions.set_env_hook(std::sync::Arc::new(|_| runwick_host::sessions::env::EnvOverlay {
        version: 1,
        set: vec![("PATH".into(), "/usr/bin:/bin".into())],
        unset: vec![],
    }));
    let b = t.call::<AssistantStart>(start(Tool::Claude, Some(a_id))).await.unwrap();
    assert!(b.live.as_ref().is_some_and(|l| l.error.is_some()), "{:?}", b.live);
    assert_eq!(request(&t, open.request.id).await.parent_id, Some(a_id));
    assert_eq!(session(&t, open.worker.session.id).await.session.parent_id, Some(a_id));
    assert_eq!(owned_by(&t, open.worker.session.id), Some(a_id));
    let held = t.call::<CollabOverview>(()).await.unwrap().held_parents;
    assert!(held.contains(&a_id) && !held.contains(&b.session.id));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_takeover_waits_for_the_delivery_lock() {
    let t = std::sync::Arc::new(T::new());
    let a = t.call::<AssistantStart>(start(Tool::Claude, None)).await.unwrap();
    let a_id = a.session.id;
    t.call::<CollabHold>(Hold { parent_id: a_id, held: true }).await.unwrap();
    let open = t.call::<CollabDelegate>(delegate(a_id, Tool::Codex, "stay open", "k")).await.unwrap();

    let lock = runwick_host::collab::engine::of(&t.host);
    let guard = lock.assign.lock().await;
    let t2 = t.clone();
    let task = tokio::spawn(async move { t2.call::<AssistantStart>(start(Tool::Claude, Some(a_id))).await });
    // The new session appears, then the takeover must be waiting for the lock.
    for _ in 0..100 {
        if t.call::<AssistantGet>(()).await.unwrap().conversations.len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(request(&t, open.request.id).await.parent_id, Some(a_id), "nothing moves while delivery decides");
    drop(guard);
    let b = task.await.unwrap().unwrap();
    assert_eq!(request(&t, open.request.id).await.parent_id, Some(b.session.id));
}
