//! The assistant session end to end against an in-process host with fake agent CLIs: where it
//! starts, which guidance it gets, how a new conversation takes over open delegated work, and
//! who may operate Runwick through the `ctl` methods.

use runwick_core::api::assistant::*;
use runwick_core::api::collab::*;
use runwick_core::api::ctl::*;
use runwick_core::api::projects::{ById, Project, ProjectUpdate, ProjectsUpdate, Workspace};
use runwick_core::api::sessions::*;
use runwick_core::rpc::{Message, Method, RpcError, codes};
use runwick_core::wire::Frame;
use runwick_host::assistant::refs;
use runwick_host::host::Ctx;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::sync::mpsc::UnboundedReceiver;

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

/// A running assistant conversation.
async fn assistant(t: &T) -> SessionId {
    t.call::<AssistantStart>(start(Tool::Claude, None)).await.unwrap().session.id
}

/// A `ctl` call from the process of `session`'s run, as `runwick ctl` inside it makes.
async fn ctl<M: Method>(t: &T, session: SessionId, p: M::Params) -> Result<M::Output, RpcError> {
    t.call_from_pid::<M>(t.pid_of(session), None, p).await
}

fn places(t: &T, ws: uuid::Uuid) -> (Project, Workspace) {
    let w = runwick_host::projects::get_workspace(&t.host.store, ws).unwrap();
    (runwick_host::projects::get_project(&t.host.store, w.project_id).unwrap(), w)
}

/// The places a connection was asked to show since the last look.
fn shown(frames: &mut UnboundedReceiver<Frame>) -> Vec<ShowRequest> {
    let mut out = Vec::new();
    while let Ok(f) = frames.try_recv() {
        if let Frame::Message(Message::Event { topic, data }) = f
            && topic == EVENT_SHOW
        {
            out.push(serde_json::from_value(data).unwrap());
        }
    }
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_the_assistant_session_may_use_ctl() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let normal = t.parent(ws).await;
    let me = assistant(&t).await;
    let worker = t.call::<CollabDelegate>(delegate(me, Tool::Claude, "work", "w")).await.unwrap().worker.session.id;
    assert_eq!(session(&t, worker).await.session.project_id, session(&t, me).await.session.project_id);

    // The assistant's own run, with or without its token.
    ctl::<CtlWhere>(&t, me, ()).await.unwrap();
    let token = t.host.sessions.issue_token(me);
    t.call_from_pid::<CtlWhere>(t.pid_of(me), Some(&token), ()).await.unwrap();
    // A program inside its terminal stays the assistant even if it claims to be a window.
    let (both, _rx) = t.window();
    both.set_peer_pid(t.pid_of(me));
    t.call_on::<CtlWhere>(&both, ()).await.unwrap();

    let denied = |what: &str, r: Result<Where, RpcError>| {
        let e = r.expect_err(what);
        assert_eq!(e.code, codes::DENIED, "{what}");
        assert_eq!(e.message, "Runwick 비서에서만 쓸 수 있어요 / only the Runwick assistant can use this", "{what}");
    };
    denied("a normal session", ctl::<CtlWhere>(&t, normal, ()).await);
    denied("a worker in the assistant folder", ctl::<CtlWhere>(&t, worker, ()).await);
    denied("a normal session's token", t.call_as::<CtlWhere>(Some(normal), ()).await);
    denied("nobody", t.call_as::<CtlWhere>(None, ()).await);
    denied("a window", t.call::<CtlWhere>(()).await);
    // The token alone proves nothing: other programs of this user can read it.
    denied("the assistant's token from an unknown process", t.call_as::<CtlWhere>(Some(me), ()).await);
    let (outside, _rx) = t.connect();
    outside.set_peer_pid(std::process::id());
    outside.set_session(me);
    denied("the assistant's token from outside its run", t.call_on::<CtlWhere>(&outside, ()).await);
    outside.interactive.store(true, Ordering::Relaxed);
    denied("a window process with the assistant's token", t.call_on::<CtlWhere>(&outside, ()).await);
    let (inside, _rx) = t.connect();
    inside.set_peer_pid(t.pid_of(normal));
    inside.set_session(me);
    denied("the assistant's token inside another session", t.call_on::<CtlWhere>(&inside, ()).await);

    // Once its run ended, its process is nobody's.
    let pid = t.pid_of(me);
    t.call::<SessionsStop>(Stop { id: me, force: true }).await.unwrap();
    for _ in 0..50 {
        if !t.host.sessions.running_ids().contains(&me) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    denied("the process of an ended run", t.call_from_pid::<CtlWhere>(pid, None, ()).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_ctl_method_refuses_everyone_but_the_assistant() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let normal = t.parent(ws).await;
    let names: Vec<&str> = t.router.names().filter(|n| n.starts_with("ctl.")).collect();
    assert!(names.contains(&CtlWhere::NAME) && names.contains(&CtlShow::NAME), "{names:?}");
    let (inside, _rx) = t.connect();
    inside.set_peer_pid(t.pid_of(normal));
    let (token, _rx) = t.connect();
    token.set_session(normal);
    let (raw, _rx) = t.connect();
    let (window, _rx) = t.window();
    for name in names {
        for (who, client) in [("session", &inside), ("token", &token), ("raw", &raw), ("window", &window)] {
            // Refused before the parameters are read: how they are wrong is nobody's business.
            for params in [serde_json::json!(null), serde_json::json!({}), serde_json::json!({ "target": "p:x" })] {
                let ctx = Ctx { host: t.host.clone(), client: client.clone() };
                let e = t.router.dispatch(ctx, name, params.clone()).await.expect_err(name);
                assert_eq!(e.code, codes::DENIED, "{name} by {who} with {params}");
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn where_reports_the_last_window_focus() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let (other_ws, _other) = t.repo();
    let normal = t.parent(ws).await;
    let me = assistant(&t).await;
    let nowhere = Where { window_open: false, project: None, workspace: None, session: None };
    assert_eq!(ctl::<CtlWhere>(&t, me, ()).await.unwrap(), nowhere);

    let (p, w) = places(&t, ws);
    let (other_p, _) = places(&t, other_ws);
    let (first, _rx1) = t.window();
    let (second, _rx2) = t.window();
    let focus = |p: &Project, w: Option<&Workspace>, s: Option<SessionId>| Focus {
        project_id: Some(p.id),
        workspace_id: w.map(|w| w.id),
        session_id: s,
    };
    t.call_on::<AssistantFocus>(&second, focus(&other_p, None, None)).await.unwrap();
    t.call_on::<AssistantFocus>(&first, focus(&p, Some(&w), Some(normal))).await.unwrap();
    let at = ctl::<CtlWhere>(&t, me, ()).await.unwrap();
    assert!(at.window_open);
    let reference = |p: &Option<Place>| p.as_ref().map(|p| p.reference.clone());
    assert_eq!(reference(&at.project), Some(refs::project_ref(&p)));
    assert_eq!(reference(&at.workspace), Some(refs::workspace_ref(&p, &w)));
    assert_eq!(reference(&at.session), Some(refs::session_ref(normal)));
    assert_eq!(at.session.as_ref().unwrap().label, "대표");
    // Each reference leads back to the same place.
    let store = &t.host.store;
    assert_eq!(refs::find_project(store, &at.project.as_ref().unwrap().reference).unwrap().id, p.id);
    assert_eq!(refs::find_workspace(store, &at.workspace.as_ref().unwrap().reference).unwrap().1.id, w.id);
    assert_eq!(refs::find_session(store, &at.session.as_ref().unwrap().reference).unwrap().id, normal);

    // Both windows closed: the last known place stays.
    t.host.bus.remove(first.id);
    t.host.bus.remove(second.id);
    let (_agent, _rx3) = t.connect();
    let closed = ctl::<CtlWhere>(&t, me, ()).await.unwrap();
    assert_eq!(closed, Where { window_open: false, ..at });

    // Only a window says where the person looks.
    let e = t.call_from_pid::<AssistantFocus>(t.pid_of(me), None, Focus::default()).await.unwrap_err();
    assert_eq!(e.code, codes::DENIED);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn where_leaves_out_places_that_are_gone_or_not_for_the_assistant() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let normal = t.parent(ws).await;
    let me = assistant(&t).await;
    let (p, w) = places(&t, ws);
    let here = Focus { project_id: Some(p.id), workspace_id: Some(w.id), session_id: Some(normal) };
    let seen = |at: Where| (at.project.is_some(), at.workspace.is_some(), at.session.is_some());

    let gone = || Some(uuid::Uuid::now_v7());
    t.call::<AssistantFocus>(Focus { project_id: gone(), workspace_id: gone(), session_id: gone() }).await.unwrap();
    assert_eq!(seen(ctl::<CtlWhere>(&t, me, ()).await.unwrap()), (false, false, false));

    let own = session(&t, me).await.session;
    let inside = Focus { project_id: Some(own.project_id), workspace_id: Some(own.workspace_id), session_id: Some(me) };
    t.call::<AssistantFocus>(inside).await.unwrap();
    assert_eq!(seen(ctl::<CtlWhere>(&t, me, ()).await.unwrap()), (false, false, false));

    t.call::<AssistantFocus>(here).await.unwrap();
    assert_eq!(seen(ctl::<CtlWhere>(&t, me, ()).await.unwrap()), (true, true, true));
    let archive_session = SessionUpdate { id: normal, archived: Some(true), ..Default::default() };
    t.call::<SessionsStop>(Stop { id: normal, force: true }).await.unwrap();
    t.call::<SessionsUpdate>(archive_session).await.unwrap();
    assert_eq!(seen(ctl::<CtlWhere>(&t, me, ()).await.unwrap()), (true, true, false));
    t.call::<ProjectsUpdate>(ProjectUpdate { id: p.id, archived: Some(true), ..Default::default() }).await.unwrap();
    assert_eq!(seen(ctl::<CtlWhere>(&t, me, ()).await.unwrap()), (false, false, false));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn show_sends_an_event_to_windows() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let normal = t.parent(ws).await;
    let me = assistant(&t).await;
    let (p, w) = places(&t, ws);
    let show = |target: String| ctl::<CtlShow>(&t, me, Target { target });
    let (agent, mut agent_frames) = t.connect();
    agent.set_session(normal);

    // No window: the place is right, nobody shows it.
    let alone = show(refs::project_ref(&p)).await.unwrap();
    assert_eq!(alone.place.reference, refs::project_ref(&p));
    assert!(!alone.window_open);

    let (_window, mut frames) = t.window();
    let project = ShowRequest { project_id: p.id, workspace_id: None, session_id: None };
    let workspace = ShowRequest { workspace_id: Some(w.id), ..project.clone() };
    let session = ShowRequest { session_id: Some(normal), ..workspace.clone() };
    for (target, want) in [
        (refs::project_ref(&p), &project),
        // Without a prefix: a project's name.
        (p.name.clone(), &project),
        (refs::workspace_ref(&p, &w), &workspace),
        (refs::session_ref(normal), &session),
    ] {
        let out = show(target.clone()).await.unwrap();
        assert!(out.window_open, "{target}");
        assert!(!out.place.reference.is_empty() && !out.place.label.is_empty(), "{out:?}");
        assert_eq!(shown(&mut frames), vec![want.clone()], "{target}");
    }
    assert!(shown(&mut agent_frames).is_empty(), "only windows hear where the person is sent");

    for target in ["p:nope", "w:nope/x", "s:00000000", "nope"] {
        assert_eq!(show(target.into()).await.unwrap_err().code, codes::NOT_FOUND, "{target}");
    }
    assert_eq!(show(refs::session_ref(me)).await.unwrap_err().code, codes::NOT_FOUND);
    assert_eq!(show("n:00000000".into()).await.unwrap_err().code, codes::INVALID, "a note has no place to open");
    assert!(shown(&mut frames).is_empty());
}
