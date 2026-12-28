//! The assistant session end to end against an in-process host with fake agent CLIs: where it
//! starts, which guidance it gets, how a new conversation takes over open delegated work, who may
//! operate Runwick through the `ctl` methods, and who answers and undoes its cards.

use runwick_core::api::assistant::*;
use runwick_core::api::collab::*;
use runwick_core::api::ctl::*;
use runwick_core::api::projects::{ById, Project, ProjectKind, ProjectUpdate, ProjectsList, ProjectsUpdate, Workspace};
use runwick_core::api::sessions::*;
use runwick_core::api::worktree::{Create, Remove, WorktreeCreate, WorktreeRemove, WorktreeRemoveCheck};
use runwick_core::rpc::{Message, Method, RpcError, codes};
use runwick_core::wire::Frame;
use runwick_host::assistant::{cards, refs};
use runwick_host::host::Ctx;
use std::future::Future;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::sync::mpsc::UnboundedReceiver;

mod common;
use common::assistant::*;
use common::*;

const ASSISTANT_HEAD: &str = "You are the Runwick assistant";
const NORMAL_HEAD: &str = "You are running inside Runwick";

fn start(tool: Tool, inherit_from: Option<SessionId>) -> StartAssistant {
    StartAssistant { tool, inherit_from, chat: false, cols: 100, rows: 30 }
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
            chat: false,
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
    let idle = session(&t, done.worker.session.id).await.session;
    assert_eq!(idle.parent_id, Some(b_id), "a worker that still runs moves, though its work is finished");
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
async fn a_conversation_cannot_continue_a_worker_that_moved() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let (old, new) = (t.parent(ws).await, t.parent(ws).await);
    let d = t.call_as::<CollabDelegate>(Some(old), delegate(old, Tool::Claude, "finish", "k")).await.unwrap();
    let worker = d.worker.session.id;
    t.until(d.request.id, "done", |r| r.status == ReqStatus::Done).await;
    let retry = Retry { id: d.request.id, mode: RetryMode::Continue, note: None, cols: 100, rows: 30 };

    // A parent that still has its worker continues it.
    let again = t.call_as::<CollabRetry>(Some(old), retry.clone()).await.unwrap();
    t.until(again.request.id, "continued", |r| r.status == ReqStatus::Done).await;

    // The worker now works for another conversation, as after a takeover; its finished work stays.
    t.host.store.with(|c| c.execute("UPDATE sessions SET parent_id = ?2 WHERE id = ?1", [worker, new])).unwrap();
    let count = || async {
        t.call::<CollabList>(RequestQuery { worker_id: Some(worker), ..Default::default() }).await.unwrap().len()
    };
    let before = count().await;
    let err = t.call_as::<CollabRetry>(Some(old), retry.clone()).await.unwrap_err();
    assert_eq!(err.code, codes::DENIED, "{err:?}");
    assert!(err.message.contains("another conversation"), "{}", err.message);
    assert_eq!(count().await, before, "the worker received nothing");
    // The person may.
    t.call::<CollabRetry>(retry).await.unwrap();
    assert_eq!(count().await, before + 1);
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

/// End a session whose CLI can no longer resume it, then continue it from the window in a new
/// session that starts with its saved conversation.
async fn hand_off(t: &T, id: SessionId) -> SessionInfo {
    end(t, id).await;
    t.host
        .store
        .with(|c| {
            c.execute("UPDATE sessions SET provider_conv_id = NULL WHERE id = ?1", [id])?;
            c.execute(
                "INSERT INTO messages (id, session_id, project_id, workspace_id, provider_msg_id, seq, role, text, at, collected_at)
                 SELECT ?2, id, project_id, workspace_id, 'first', 0, 'user', 'earlier words', created_at, created_at
                 FROM sessions WHERE id = ?1",
                [id, uuid::Uuid::now_v7()],
            )
        })
        .unwrap();
    t.call::<SessionsHandoff>(HandoffSession { id, cols: 100, rows: 30 }).await.unwrap()
}

async fn conversations(t: &T) -> Vec<SessionId> {
    t.call::<AssistantGet>(()).await.unwrap().conversations.iter().map(|i| i.session.id).collect()
}

/// An ordinary session in every way that counts, wherever it runs.
async fn assert_not_the_assistant(t: &T, info: &SessionInfo, what: &str) {
    let id = info.session.id;
    let e = ctl::<CtlWhere>(t, id, ()).await.expect_err(what);
    assert_eq!(e.code, codes::DENIED, "{what}");
    let text = guidance_of(t, info).unwrap();
    assert!(text.starts_with(NORMAL_HEAD) && !text.contains(ASSISTANT_HEAD), "{what}: {text}");
    assert!(!conversations(t).await.contains(&id), "{what} is listed");
    let e = t.call::<AssistantStart>(start(Tool::Claude, Some(id))).await.expect_err(what);
    assert_eq!(e.code, codes::INVALID, "{what} can be taken over");
}

async fn assert_the_assistant(t: &T, info: &SessionInfo, what: &str) {
    ctl::<CtlWhere>(t, info.session.id, ()).await.unwrap_or_else(|e| panic!("{what}: {e:?}"));
    assert!(guidance_of(t, info).unwrap().starts_with(ASSISTANT_HEAD), "{what}");
    assert!(conversations(t).await.contains(&info.session.id), "{what} is not listed");
}

/// Apply the project's file as a sync does after someone changed its `kind` in the repository.
fn sync_kind(t: &T, project: uuid::Uuid, kind: &str) {
    use runwick_host::env::{EnvService, secrets::FileStore};
    use runwick_host::sync::kinds::{self, Cx, Device};
    let home = runwick_core::paths::home();
    let env = EnvService::new(Box::new(FileStore { path: home.join("no-secrets.json") }));
    let device = Device { host_id: t.host.info.host_id, name: "test".into() };
    let cx = Cx { store: &t.host.store, home: &home, env: &env, device: &device };
    let path = kinds::projects::path_of(project);
    t.host
        .store
        .tx(|c| {
            let mut file = kinds::render_shared(&cx, c)?.remove(&path).unwrap();
            file["kind"] = kind.into();
            file["name"] = "from the repository".into();
            kinds::projects::apply(&cx, c, &path, Some(&file)).unwrap();
            Ok(())
        })
        .unwrap();
    let applied = runwick_host::projects::get_project(&t.host.store, project).unwrap();
    assert_eq!(applied.name, "from the repository", "the rest of the file counts");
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
    end(&t, me).await;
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
    // The assistant's own token, presented by a process the host does not know.
    let me = assistant(&t).await;
    let (own_token, _rx) = t.connect();
    own_token.set_session(me);
    let d = t.call::<CollabDelegate>(delegate(me, Tool::Claude, "work", "w")).await.unwrap();
    assert_eq!(d.worker.session.cwd, session(&t, me).await.session.cwd);
    let (worker, _rx) = t.connect();
    worker.set_peer_pid(t.pid_of(d.worker.session.id));
    let callers = [
        ("session", &inside),
        ("token", &token),
        ("raw", &raw),
        ("window", &window),
        ("the assistant's token from an unknown process", &own_token),
        ("a worker in the assistant's folder", &worker),
    ];
    for name in names {
        for (who, client) in callers {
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
async fn the_sync_repository_cannot_make_a_session_the_assistant() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let normal = window_start(&t, ws).await;
    sync_kind(&t, normal.session.project_id, "assistant");
    let project = places(&t, ws).0;
    assert_eq!(project.kind, ProjectKind::Normal, "the person's project is not hidden");
    assert_not_the_assistant(&t, &normal, "a session of a project marked in the repository").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_sync_repository_cannot_take_the_assistant_away() {
    let t = T::new();
    let me = t.call::<AssistantStart>(start(Tool::Claude, None)).await.unwrap();
    sync_kind(&t, me.session.project_id, "normal");
    let project = places(&t, me.session.workspace_id).0;
    assert_eq!(project.kind, ProjectKind::Assistant, "the assistant stays out of the project list");
    assert_the_assistant(&t, &me, "the running assistant").await;
    assert_eq!(t.call::<AssistantGet>(()).await.unwrap().project_id, Some(project.id));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_handed_off_in_the_assistant_folder_is_a_normal_session() {
    let t = T::new();
    let me = assistant(&t).await;
    let worker = t.call::<CollabDelegate>(delegate(me, Tool::Claude, "work", "w")).await.unwrap().worker;
    let next = hand_off(&t, worker.session.id).await;
    assert_eq!(next.session.project_id, session(&t, me).await.session.project_id);
    assert_eq!((next.session.parent_id, next.session.source_session_id), (None, Some(worker.session.id)));
    assert_not_the_assistant(&t, &next, "a worker's hand-off").await;
    // Nor does handing it off again.
    let again = hand_off(&t, next.session.id).await;
    assert_not_the_assistant(&t, &again, "a second hand-off").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_assistant_conversation_handed_off_is_still_the_assistant() {
    let t = T::new();
    let me = assistant(&t).await;
    let next = hand_off(&t, me).await;
    assert_eq!(next.session.source_session_id, Some(me));
    assert_the_assistant(&t, &next, "a continued assistant conversation").await;
    t.call::<AssistantStart>(start(Tool::Claude, Some(next.session.id))).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_assistant_is_known_before_its_cli_starts() {
    let t = T::new();
    // The launch guidance is chosen while the run starts.
    let launched = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = launched.clone();
    t.host.sessions.set_guidance_hook(std::sync::Arc::new(move |host, s| {
        seen.lock().unwrap().push((s.id, runwick_host::assistant::is_assistant(&host.store, s)));
        None
    }));
    let me = assistant(&t).await;
    let next = hand_off(&t, me).await.session.id;
    assert_eq!(*launched.lock().unwrap(), vec![(me, true), (next, true)]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_started_in_the_assistant_workspace_is_a_normal_one() {
    let t = T::new();
    let me = assistant(&t).await;
    let ws = session(&t, me).await.session.workspace_id;
    assert_not_the_assistant(&t, &window_start(&t, ws).await, "a session the window started there").await;
    // Work the person hands out there without a delegating session.
    let alone = Delegate {
        parent_id: None,
        workspace_id: Some(ws),
        source: Source::Person,
        ..delegate(me, Tool::Claude, "work", "alone")
    };
    let worker = t.call::<CollabDelegate>(alone).await.unwrap().worker;
    assert_eq!(worker.session.parent_id, None);
    assert_not_the_assistant(&t, &worker, "a worker without a delegating session").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_assistant_list_has_the_conversations_of_other_computers() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let me = assistant(&t).await;
    let normal = places(&t, ws).0;
    // As a sync leaves them: another computer's assistant project without a folder here, and
    // its sessions as records that never run here.
    let (project, space) = (uuid::Uuid::now_v7(), uuid::Uuid::now_v7());
    let root = runwick_core::paths::home().join("unlinked").join(project.to_string());
    let at = "2026-01-01T00:00:00.000Z";
    let synced = |project: uuid::Uuid, space: uuid::Uuid, tool: &str, parent: Option<SessionId>, archived: bool| {
        let id = uuid::Uuid::now_v7();
        t.host
            .store
            .with(|c| {
                c.execute(
                    "INSERT INTO sessions (id, project_id, workspace_id, title, tool, cwd, created_at, parent_id, archived, origin_host, origin_device)
                     VALUES (?1, ?2, ?3, 's', ?4, '/', ?5, ?6, ?7, ?8, 'Mac mini')",
                    rusqlite::params![id, project, space, tool, at, parent, archived, uuid::Uuid::now_v7()],
                )
            })
            .unwrap();
        id
    };
    t.host
        .store
        .with(|c| {
            c.execute(
                "INSERT INTO projects (id, name, root, kind, created_at) VALUES (?1, 'Runwick 비서', ?2, 'assistant', ?3)",
                rusqlite::params![project, root.to_string_lossy(), at],
            )?;
            c.execute(
                "INSERT INTO workspaces (id, project_id, name, path, kind, created_at) VALUES (?1, ?2, 'w', ?3, 'default', ?4)",
                rusqlite::params![space, project, root.to_string_lossy(), at],
            )
        })
        .unwrap();
    let there = synced(project, space, "codex", None, false);
    synced(project, space, "shell", None, false);
    synced(project, space, "claude", Some(there), false);
    synced(project, space, "claude", None, true);
    synced(normal.id, ws, "claude", None, false);
    assert_eq!(conversations(&t).await, vec![me, there], "newest first");
    // It is listed to be read; it is not this computer's assistant.
    let record = session(&t, there).await;
    assert!(!runwick_host::assistant::is_assistant(&t.host.store, &record.session));
    let e = t.call::<AssistantStart>(start(Tool::Claude, Some(there))).await.unwrap_err();
    assert_eq!(e.code, codes::INVALID);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn printed_references_lead_back_when_names_repeat() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let (other, _other) = t.repo();
    let me = assistant(&t).await;
    for ws in [ws, other] {
        let rename = ProjectUpdate { id: places(&t, ws).0.id, name: Some("api".into()), ..Default::default() };
        t.call::<ProjectsUpdate>(rename).await.unwrap();
    }
    let normal = t.parent(ws).await;
    // Another session whose id ends in the same digits.
    let mut twin = *normal.as_bytes();
    twin[0] ^= 1;
    t.host
        .store
        .with(|c| {
            c.execute(
                "INSERT INTO sessions (id, project_id, workspace_id, title, tool, cwd, created_at)
                 SELECT ?2, project_id, workspace_id, 'twin', tool, cwd, created_at FROM sessions WHERE id = ?1",
                [normal, uuid::Uuid::from_bytes(twin)],
            )
        })
        .unwrap();

    let (p, w) = places(&t, ws);
    let focus = Focus { project_id: Some(p.id), workspace_id: Some(w.id), session_id: Some(normal) };
    t.call::<AssistantFocus>(focus).await.unwrap();
    let (_window, mut frames) = t.window();
    let at = ctl::<CtlWhere>(&t, me, ()).await.unwrap();
    let project = ShowRequest { project_id: p.id, workspace_id: None, session_id: None };
    let workspace = ShowRequest { workspace_id: Some(w.id), ..project.clone() };
    let one = ShowRequest { session_id: Some(normal), ..workspace.clone() };
    for (place, want) in [(at.project, project), (at.workspace, workspace), (at.session, one)] {
        let place = place.unwrap();
        // What `where` prints, `show` accepts, and prints the same again.
        let out = ctl::<CtlShow>(&t, me, Target { target: place.reference.clone() })
            .await
            .unwrap_or_else(|e| panic!("{}: {}", place.reference, e.message));
        assert_eq!(out.place, place);
        assert_eq!(shown(&mut frames), vec![want]);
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

/// Something the assistant asks the person to allow: the command that waits for the answer, and
/// its card.
async fn ask(t: &T, me: SessionId) -> (tokio::task::JoinHandle<Result<&'static str, RpcError>>, Card) {
    let host = t.host.clone();
    let command = tokio::spawn(async move {
        let (what, target) = ("세션 멈추기 · 대표".to_string(), CardTarget::default());
        cards::confirmed(&host, me, CardKind::SessionStop, what, None, target, async { Ok("stopped".into()) }).await
    });
    for _ in 0..100 {
        if let Some(card) = t.call::<AssistantCards>(ById { id: me }).await.unwrap().pop() {
            return (command, card);
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no card appeared");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_assistant_cannot_answer_its_own_card() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let normal = t.parent(ws).await;
    let me = assistant(&t).await;
    let worker = t.call::<CollabDelegate>(delegate(me, Tool::Claude, "work", "w")).await.unwrap().worker.session.id;
    let (command, asked) = ask(&t, me).await;
    assert_eq!(asked.status, CardStatus::Waiting);

    let mut callers = Vec::new();
    for session in [me, worker, normal] {
        for claims_to_be_a_window in [false, true] {
            let (client, frames) = if claims_to_be_a_window { t.window() } else { t.connect() };
            client.set_peer_pid(t.pid_of(session));
            client.set_session(session);
            callers.push((client, frames));
        }
    }
    let (token, frames) = t.connect();
    token.set_session(me);
    callers.push((token, frames));
    callers.push(t.connect());
    for (n, (client, _frames)) in callers.iter().enumerate() {
        for allow in [true, false] {
            let e = t.call_on::<AssistantDecide>(client, Decide { card_id: asked.id, allow }).await.unwrap_err();
            assert_eq!(e.code, codes::DENIED, "caller {n}");
        }
        let e = t.call_on::<AssistantUndo>(client, ById { id: asked.id }).await.unwrap_err();
        assert_eq!(e.code, codes::DENIED, "caller {n}");
    }
    assert_eq!(card(&t, me, asked.id).await, asked, "still waiting");
    assert!(!command.is_finished());

    // The person's window can.
    let allowed = t.call::<AssistantDecide>(Decide { card_id: asked.id, allow: true }).await.unwrap();
    assert_eq!(allowed.id, asked.id);
    assert_eq!(command.await.unwrap().unwrap(), "stopped");
    assert_eq!(card(&t, me, asked.id).await.status, CardStatus::Done);
}

/// A command of `me` that asks the person; its action waits for `go` and then says whether it ran.
fn ask_with(
    t: &T,
    me: SessionId,
    what: &str,
    go: tokio::sync::oneshot::Receiver<()>,
) -> tokio::task::JoinHandle<Result<&'static str, RpcError>> {
    let (host, what) = (t.host.clone(), what.to_string());
    tokio::spawn(async move {
        let run = async move {
            let _ = go.await;
            Ok("ran".into())
        };
        cards::confirmed(&host, me, CardKind::SessionStop, what, None, CardTarget::default(), run).await
    })
}

/// The newest card of `me` that waits for the person, once there is one.
async fn waiting_card(t: &T, me: SessionId) -> Card {
    for _ in 0..200 {
        if let Some(card) = cards_of(t, me).await.into_iter().find(|c| c.status == CardStatus::Waiting) {
            return card;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no card waited");
}

/// When the run of the asking conversation ends, what it asks waits for nobody: its waiting
/// cards end as unanswered ones do, the command behind each gets the usual answer, and nothing is
/// done. A card already answered, and the cards of other conversations, stay as they are.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_end_of_a_conversations_run_ends_what_it_asks() {
    let t = T::new();
    let me = assistant(&t).await;
    // Allowed, and its action still runs as the conversation ends.
    let (release, go) = tokio::sync::oneshot::channel();
    let running = ask_with(&t, me, "멈추기 · 허용한 것", go);
    let allowed = answer_with(&t, me, true, |_| {}).await;
    assert_eq!(allowed.status, CardStatus::Running);
    // Declined.
    let (_never, go) = tokio::sync::oneshot::channel();
    let declined = ask_with(&t, me, "멈추기 · 거절한 것", go);
    let refused = answer_with(&t, me, false, |_| {}).await;
    assert_eq!(declined.await.unwrap().unwrap_err().code, codes::DECLINED);
    // Still waiting, here and in another conversation.
    let (go_now, go) = tokio::sync::oneshot::channel();
    go_now.send(()).unwrap();
    let waiting = ask_with(&t, me, "멈추기 · 기다리는 것", go);
    let asked = waiting_card(&t, me).await;
    let other = uuid::Uuid::now_v7();
    let (other_go, go) = tokio::sync::oneshot::channel();
    let elsewhere = ask_with(&t, other, "멈추기 · 다른 대화", go);
    let other_card = waiting_card(&t, other).await;

    end(&t, me).await;
    let out = tokio::time::timeout(Duration::from_secs(10), waiting)
        .await
        .expect("the command stops waiting when its conversation's run ends")
        .unwrap();
    let e = out.expect_err("nothing was done");
    assert_eq!(e.code, codes::DECLINED, "{}", e.message);
    let expired = card(&t, me, asked.id).await;
    assert_eq!((expired.status, expired.decided_at), (CardStatus::Expired, None));
    let late = t.call::<AssistantDecide>(Decide { card_id: asked.id, allow: true }).await.unwrap_err();
    assert_eq!(late.code, codes::CONFLICT, "too late to allow");
    assert_eq!(card(&t, me, asked.id).await.status, CardStatus::Expired);

    assert_eq!(card(&t, me, refused.id).await.status, CardStatus::Denied, "a declined card stays declined");
    assert_eq!(card(&t, me, allowed.id).await.status, CardStatus::Running, "an allowed action goes on");
    release.send(()).unwrap();
    assert_eq!(running.await.unwrap().unwrap(), "ran");
    assert_eq!(card(&t, me, allowed.id).await.status, CardStatus::Done);

    assert_eq!(card(&t, other, other_card.id).await.status, CardStatus::Waiting, "another conversation still asks");
    assert!(!elsewhere.is_finished());
    other_go.send(()).unwrap();
    t.call::<AssistantDecide>(Decide { card_id: other_card.id, allow: true }).await.unwrap();
    assert_eq!(elsewhere.await.unwrap().unwrap(), "ran");
}

fn running(t: &T, id: SessionId) -> bool {
    t.host.sessions.running_ids().contains(&id)
}

/// A card the assistant leaves for a session it started or delegated to.
fn session_card(t: &T, me: SessionId, kind: CardKind, s: &Session) -> Card {
    let target = CardTarget {
        project_id: Some(s.project_id),
        workspace_id: Some(s.workspace_id),
        session_id: Some(s.id),
        note_id: None,
    };
    cards::record(&t.host, me, kind, "작업자 시작".into(), None, target).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn undoing_a_start_stops_and_archives_it() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let me = assistant(&t).await;
    let s = window_start(&t, ws).await.session;
    let made = session_card(&t, me, CardKind::SessionStart, &s);
    assert!(made.can_undo && running(&t, s.id));
    // Two windows at once: it is undone once.
    let undo = || t.call::<AssistantUndo>(ById { id: made.id });
    let (a, b) = tokio::join!(undo(), undo());
    let (undone, refused) = if a.is_ok() { (a.unwrap(), b.unwrap_err()) } else { (b.unwrap(), a.unwrap_err()) };
    assert_eq!((undone.status, undone.can_undo), (CardStatus::Undone, false));
    assert_eq!(undone.summary, made.summary);
    assert_eq!(refused.code, codes::CONFLICT);
    assert!(!running(&t, s.id));
    assert!(session(&t, s.id).await.session.archived);
    assert!(running(&t, me), "the assistant itself goes on");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn undoing_a_delegation_cancels_its_queued_work_and_keeps_the_worktree() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let me = assistant(&t).await;
    t.call::<CollabHold>(Hold { parent_id: me, held: true }).await.unwrap();
    let d = Delegate {
        workspace_id: Some(ws),
        split: Some("feat/undo-me".into()),
        ..delegate(me, Tool::Claude, "never delivered", "k")
    };
    let d = t.call::<CollabDelegate>(d).await.unwrap();
    let worker = d.worker.session.clone();
    assert_eq!(d.request.status, ReqStatus::Queued);
    let made = session_card(&t, me, CardKind::Delegate, &worker);
    let undone = t.call::<AssistantUndo>(ById { id: made.id }).await.unwrap();
    assert_eq!(undone.status, CardStatus::Undone);
    assert_eq!(request(&t, d.request.id).await.status, ReqStatus::Cancelled);
    assert!(!running(&t, worker.id));
    assert!(session(&t, worker.id).await.session.archived);
    // The folder stays, and the card says so.
    assert!(std::path::Path::new(&worker.cwd).join("a.txt").is_file());
    assert!(!places(&t, worker.workspace_id).1.archived);
    assert_eq!(undone.summary, "작업자 시작 · 분리한 공간은 남겨 뒀어요 (undo-me)");

    // Released, the cancelled work is still not delivered to anyone.
    t.call::<CollabHold>(Hold { parent_id: me, held: false }).await.unwrap();
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(request(&t, d.request.id).await.status, ReqStatus::Cancelled);
}

/// Only a worktree the delegation made is news to the person.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn undoing_a_delegation_into_an_existing_worktree_says_nothing_of_it() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let me = assistant(&t).await;
    t.call::<CollabHold>(Hold { parent_id: me, held: true }).await.unwrap();
    let split = Delegate {
        workspace_id: Some(ws),
        split: Some("feat/shared".into()),
        ..delegate(me, Tool::Claude, "first", "first")
    };
    let first = t.call::<CollabDelegate>(split).await.unwrap().worker.session;
    let into = Delegate { workspace_id: Some(first.workspace_id), ..delegate(me, Tool::Claude, "second", "second") };
    let second = t.call::<CollabDelegate>(into).await.unwrap().worker.session;
    assert_eq!(second.workspace_id, first.workspace_id);
    let made = session_card(&t, me, CardKind::Delegate, &second);
    let undone = t.call::<AssistantUndo>(ById { id: made.id }).await.unwrap();
    assert_eq!((undone.status, undone.summary), (CardStatus::Undone, made.summary));
    assert!(running(&t, first.id), "the other worker goes on");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn undoing_a_delivered_delegation_stops_the_worker() {
    let t = T::new();
    let me = assistant(&t).await;
    let d = t.call::<CollabDelegate>(delegate(me, Tool::Codex, "stay open", "k")).await.unwrap();
    t.until(d.request.id, "delivery", |r| r.status.holds_slot()).await;
    let made = session_card(&t, me, CardKind::Delegate, &d.worker.session);
    let undone = t.call::<AssistantUndo>(ById { id: made.id }).await.unwrap();
    assert_eq!((undone.status, undone.summary), (CardStatus::Undone, made.summary), "no worktree to speak of");
    assert!(!running(&t, d.worker.session.id));
    assert!(session(&t, d.worker.session.id).await.session.archived);
    t.until(d.request.id, "the end of the request", |r| r.status == ReqStatus::Failed).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn undoing_a_worktree_removes_only_an_untouched_one() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let me = assistant(&t).await;
    let create = Create {
        workspace_id: ws,
        name: "fresh".into(),
        branch: "feat/fresh".into(),
        base: None,
        use_existing_branch: false,
        path: None,
        carry_changes: false,
        tool: None,
        cols: 100,
        rows: 30,
    };
    let w = t.call::<WorktreeCreate>(create).await.unwrap().workspace.unwrap();
    let target = CardTarget { project_id: Some(w.project_id), workspace_id: Some(w.id), ..Default::default() };
    let made = cards::record(&t.host, me, CardKind::WorktreeNew, "worktree".into(), None, target).unwrap();
    let undo = || t.call::<AssistantUndo>(ById { id: made.id });
    let dir = std::path::Path::new(&w.path);
    let refused = |what: &str, r: Result<Card, RpcError>| {
        let e = r.expect_err(what);
        assert_eq!(
            (e.code.as_str(), e.message.as_str()),
            (codes::CONFLICT, "바뀐 파일이 있어 지우지 않았어요"),
            "{what}"
        );
        assert!(dir.join("a.txt").is_file(), "{what}");
    };

    std::fs::write(dir.join("new.txt"), "new\n").unwrap();
    refused("an untracked file", undo().await);
    std::fs::remove_file(dir.join("new.txt")).unwrap();
    std::fs::write(dir.join("a.txt"), "changed\n").unwrap();
    refused("a changed file", undo().await);
    git(dir, &["commit", "-qam", "work"]);
    refused("a commit", undo().await);
    let kept = card(&t, me, made.id).await;
    assert_eq!((kept.status, kept.can_undo), (CardStatus::Done, true));

    git(dir, &["reset", "-q", "--hard", "HEAD~1"]);
    assert_eq!(undo().await.unwrap().status, CardStatus::Undone);
    assert!(!dir.exists());
    assert!(places(&t, w.id).1.archived);
}

// --- Projects and worktrees ---

fn add(path: &std::path::Path, name: Option<&str>) -> ProjectAdd {
    ProjectAdd { path: path.to_string_lossy().into_owned(), name: name.map(str::to_string), group: None }
}

fn edit(target: &str) -> ProjectEdit {
    ProjectEdit { target: target.into(), name: None, favorite: None, group: None, archived: None }
}

fn project_of(t: &T, id: uuid::Uuid) -> Project {
    runwick_host::projects::get_project(&t.host.store, id).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn registering_a_folder_records_a_card() {
    let t = T::new();
    let me = assistant(&t).await;
    let dir = folder();
    let row = ctl::<CtlProjectAdd>(&t, me, add(&dir, Some("Shop"))).await.unwrap();
    assert_eq!(row.project.name, "Shop");
    assert_eq!(row.project.root, dir.to_string_lossy());
    assert_eq!(row.place.reference, "p:Shop");
    let card = cards_of(&t, me).await.remove(0);
    assert_eq!(
        (card.kind, card.status, card.summary.as_str()),
        (CardKind::ProjectAdd, CardStatus::Done, "프로젝트 등록 · Shop")
    );
    assert_eq!(card.target.project_id, Some(row.project.id));
    assert!(card.target.workspace_id.is_some());
    assert!(card.detail.as_deref().unwrap().contains(&*dir.to_string_lossy()));
    assert!(card.can_undo);
    // Undo archives what it created.
    let undone = t.call::<AssistantUndo>(ById { id: card.id }).await.unwrap();
    assert_eq!(undone.status, CardStatus::Undone);
    assert!(project_of(&t, row.project.id).archived);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn registering_a_known_folder_returns_it_without_a_card() {
    let t = T::new();
    let (ws, dir) = t.repo();
    let me = assistant(&t).await;
    let known = places(&t, ws).0;
    let row = ctl::<CtlProjectAdd>(&t, me, add(&dir, Some("Other name"))).await.unwrap();
    assert_eq!((row.project.id, row.project.name.as_str()), (known.id, known.name.as_str()));
    assert!(cards_of(&t, me).await.is_empty(), "undo of a card for it could archive the person's project");
    // Through `~` or a link the folder is the same one.
    let link = folder().join("link");
    std::os::unix::fs::symlink(&dir, &link).unwrap();
    assert_eq!(ctl::<CtlProjectAdd>(&t, me, add(&link, None)).await.unwrap().project.id, known.id);
    assert!(cards_of(&t, me).await.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_assistant_folder_cannot_be_registered() {
    let t = T::new();
    let me = assistant(&t).await;
    let home = runwick_core::paths::home();
    let inside = runwick_core::paths::assistant_dir().join("sub");
    std::fs::create_dir_all(&inside).unwrap();
    let outside = folder();
    let link = outside.join("into-home");
    std::os::unix::fs::symlink(&home, &link).unwrap();
    let around = outside.join("x");
    std::fs::create_dir_all(&around).unwrap();
    let dotdot = home.join("sub").join("..");
    std::fs::create_dir_all(home.join("sub")).unwrap();
    let before = t.call::<ProjectsList>(()).await.unwrap().len();
    let cases = [
        runwick_core::paths::assistant_dir(),
        inside,
        home.clone(),
        link.clone(),
        link.join("assistant"),
        dotdot,
        around.join("..").join("into-home"),
    ];
    for path in cases {
        let e = ctl::<CtlProjectAdd>(&t, me, add(&path, None)).await.unwrap_err();
        assert_eq!(e.code, codes::INVALID, "{}", path.display());
    }
    assert_eq!(t.call::<ProjectsList>(()).await.unwrap().len(), before, "nothing was registered");
    // A folder above it is the person's to register.
    let above = std::fs::canonicalize(home.parent().unwrap()).unwrap();
    ctl::<CtlProjectAdd>(&t, me, add(&above, None)).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_relative_or_missing_path_is_refused() {
    let t = T::new();
    let me = assistant(&t).await;
    let file = folder().join("file.txt");
    std::fs::write(&file, "x").unwrap();
    for path in ["relative/dir", ".", "", "/no/such/folder/here", &file.to_string_lossy()] {
        let e =
            ctl::<CtlProjectAdd>(&t, me, ProjectAdd { path: path.into(), name: None, group: None }).await.unwrap_err();
        assert_eq!(e.code, codes::INVALID, "{path:?}");
    }
    let empty = ctl::<CtlProjectAdd>(&t, me, add(&folder(), Some("  "))).await.unwrap_err();
    assert_eq!(empty.code, codes::INVALID);
    assert!(ctl::<CtlProjects>(&t, me, ()).await.unwrap().is_empty());
    assert!(cards_of(&t, me).await.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn adding_an_archived_projects_folder_brings_it_back() {
    let t = T::new();
    let (ws, dir) = t.repo();
    let me = assistant(&t).await;
    let known = places(&t, ws).0;
    t.call::<ProjectsUpdate>(ProjectUpdate { id: known.id, archived: Some(true), ..Default::default() }).await.unwrap();
    assert!(ctl::<CtlProjects>(&t, me, ()).await.unwrap().is_empty(), "archived is out of reach");
    let row = ctl::<CtlProjectAdd>(&t, me, add(&dir, Some("ignored"))).await.unwrap();
    assert_eq!((row.project.id, row.project.archived), (known.id, false));
    assert_eq!(row.project.name, known.name);
    let card = cards_of(&t, me).await.remove(0);
    assert_eq!((card.kind, card.status), (CardKind::ProjectUpdate, CardStatus::Done));
    assert!(card.summary.starts_with("프로젝트 다시 쓰기"), "{}", card.summary);
    assert!(!card.can_undo, "undo would archive the person's project");
    assert_eq!(card.target.project_id, Some(known.id));
    assert_eq!(card.target.workspace_id, Some(ws));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn adding_a_linked_worktrees_folder_attaches_it_to_its_project() {
    let t = T::new();
    let (ws, dir) = t.repo();
    let me = assistant(&t).await;
    let known = places(&t, ws).0;
    let linked = folder().join("linked");
    git(&dir, &["worktree", "add", "-q", "-b", "side", &linked.to_string_lossy()]);
    let row = ctl::<CtlProjectAdd>(&t, me, add(&linked, None)).await.unwrap();
    assert_eq!(row.project.id, known.id);
    let card = cards_of(&t, me).await.remove(0);
    assert_eq!((card.kind, card.status), (CardKind::ProjectUpdate, CardStatus::Done));
    assert!(card.summary.starts_with("작업 공간 연결"), "{}", card.summary);
    assert!(!card.can_undo);
    let attached = card.target.workspace_id.unwrap();
    assert_ne!(attached, ws);
    assert_eq!(places(&t, attached).1.path, std::fs::canonicalize(&linked).unwrap().to_string_lossy());
    // Again: nothing changes, nothing is said.
    ctl::<CtlProjectAdd>(&t, me, add(&linked, None)).await.unwrap();
    assert_eq!(cards_of(&t, me).await.len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn archiving_waits_for_the_person() {
    let t = T::new();
    let (ws, dir) = t.repo();
    let normal = t.parent(ws).await;
    let me = assistant(&t).await;
    let p = places(&t, ws).0;
    let target = refs::project_ref(&p);
    let archive = || ProjectEdit { archived: Some(true), ..edit(&target) };

    let e = asked::<CtlProjectUpdate>(&t, me, archive(), false).await.unwrap_err();
    assert_eq!(e.code, codes::DECLINED);
    assert!(!project_of(&t, p.id).archived);
    assert_eq!(cards_of(&t, me).await[0].status, CardStatus::Denied);

    let (out, answered) = tokio::join!(
        ctl::<CtlProjectUpdate>(&t, me, archive()),
        answer_with(&t, me, true, |card| {
            // What the person is asked about: the folder and what happens to running work.
            let detail = card.detail.as_deref().unwrap();
            assert!(detail.contains(&*dir.to_string_lossy()) && detail.contains("1개"), "{detail}");
            assert_eq!(card.kind, CardKind::ProjectArchive);
            assert_eq!(card.target.project_id, Some(p.id));
            assert!(!project_of(&t, p.id).archived, "nothing before the answer");
        })
    );
    assert!(out.unwrap().project.archived);
    assert_eq!(answered.id, cards_of(&t, me).await[0].id);
    assert!(project_of(&t, p.id).archived);
    assert_eq!(cards_of(&t, me).await[0].status, CardStatus::Done);
    assert!(running(&t, normal), "archiving a project leaves its sessions running");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn renaming_and_favoriting_happen_at_once_and_leave_a_card() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let me = assistant(&t).await;
    let p = places(&t, ws).0;
    let row = ctl::<CtlProjectUpdate>(
        &t,
        me,
        ProjectEdit { name: Some("  Renamed ".into()), favorite: Some(true), ..edit(&refs::project_ref(&p)) },
    )
    .await
    .unwrap();
    assert_eq!((row.project.name.as_str(), row.project.favorite), ("Renamed", true));
    assert_eq!(row.place.reference, "p:Renamed");
    let card = cards_of(&t, me).await.remove(0);
    assert_eq!((card.kind, card.status), (CardKind::ProjectUpdate, CardStatus::Done));
    assert!(card.summary.contains("Renamed") && !card.can_undo);
    assert_eq!(card.target.project_id, Some(p.id));
    assert!(card.detail.as_deref().unwrap().contains(&p.name), "the old name is said too");

    let n = cards_of(&t, me).await.len();
    let invalid = |what: &str, e: RpcError| assert_eq!(e.code, codes::INVALID, "{what}: {}", e.message);
    let target = "p:Renamed";
    invalid("nothing to change", ctl::<CtlProjectUpdate>(&t, me, edit(target)).await.unwrap_err());
    invalid(
        "empty name",
        ctl::<CtlProjectUpdate>(&t, me, ProjectEdit { name: Some(" ".into()), ..edit(target) }).await.unwrap_err(),
    );
    for combined in [
        ProjectEdit { archived: Some(true), name: Some("x".into()), ..edit(target) },
        ProjectEdit { archived: Some(true), favorite: Some(false), ..edit(target) },
        ProjectEdit { archived: Some(true), group: Some(String::new()), ..edit(target) },
    ] {
        invalid("archive with more", ctl::<CtlProjectUpdate>(&t, me, combined).await.unwrap_err());
    }
    let back =
        ctl::<CtlProjectUpdate>(&t, me, ProjectEdit { archived: Some(false), ..edit(target) }).await.unwrap_err();
    invalid("bringing back", back.clone());
    assert!(back.message.contains("project_add") || back.message.contains("폴더"), "{}", back.message);
    assert_eq!(ctl::<CtlProjectUpdate>(&t, me, edit("p:nope")).await.unwrap_err().code, codes::NOT_FOUND);
    assert_eq!(cards_of(&t, me).await.len(), n, "a refusal leaves no card");
    assert!(!project_of(&t, p.id).archived && project_of(&t, p.id).name == "Renamed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_assistant_sorts_projects_into_groups() {
    let t = T::new();
    let me = assistant(&t).await;
    let groups = async || ctl::<CtlGroups>(&t, me, ()).await.unwrap();
    // A group that is not there: said with what there is, and nothing is registered.
    let into = |dir: &std::path::Path, group: &str| ProjectAdd { group: Some(group.into()), ..add(dir, None) };
    let dir = folder();
    let e = ctl::<CtlProjectAdd>(&t, me, into(&dir, "Clients")).await.unwrap_err();
    assert_eq!(e.code, codes::NOT_FOUND);
    assert!(ctl::<CtlProjects>(&t, me, ()).await.unwrap().is_empty());

    let made = ctl::<CtlGroupNew>(&t, me, GroupNew { name: " Clients ".into() }).await.unwrap();
    assert_eq!((made.name.as_str(), made.projects), ("Clients", 0));
    let twice = ctl::<CtlGroupNew>(&t, me, GroupNew { name: "clients".into() }).await.unwrap_err();
    assert_eq!(twice.code, codes::INVALID);

    let row = ctl::<CtlProjectAdd>(&t, me, into(&dir, "clients")).await.unwrap();
    assert_eq!((row.group.as_deref(), row.project.group_id), (Some("Clients"), Some(made.id)));
    assert!(cards_of(&t, me).await[0].detail.as_deref().unwrap().contains("그룹: Clients"));
    assert_eq!(groups().await[0].projects, 1);

    let target = row.place.reference;
    let to = |group: &str| ProjectEdit { group: Some(group.into()), ..edit(&target) };
    assert_eq!(ctl::<CtlProjectUpdate>(&t, me, to("nope")).await.unwrap_err().code, codes::NOT_FOUND);
    assert_eq!(ctl::<CtlProjectUpdate>(&t, me, to("")).await.unwrap().group, None);
    // One that is registered already goes there too, and by id.
    let row = ctl::<CtlProjectAdd>(&t, me, into(&dir, &made.id.to_string())).await.unwrap();
    assert_eq!(row.group.as_deref(), Some("Clients"));

    let p = Rename { target: "Clients".into(), title: "Work".into() };
    assert_eq!(ctl::<CtlGroupRename>(&t, me, p).await.unwrap().name, "Work");
    t.ask_first(false);
    ctl::<CtlGroupDelete>(&t, me, Target { target: "Work".into() }).await.unwrap();
    assert!(groups().await.is_empty());
    let left = ctl::<CtlProjects>(&t, me, ()).await.unwrap();
    assert_eq!((left.len(), &left[0].group), (1, &None), "the project stays");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_places_in_reach_are_listed() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let (hidden, _hidden_dir) = t.repo();
    let me = assistant(&t).await;
    let archived = places(&t, hidden).0;
    t.call::<ProjectsUpdate>(ProjectUpdate { id: archived.id, archived: Some(true), ..Default::default() })
        .await
        .unwrap();
    let rows = ctl::<CtlProjects>(&t, me, ()).await.unwrap();
    let p = places(&t, ws).0;
    assert_eq!(rows.iter().map(|r| r.project.id).collect::<Vec<_>>(), vec![p.id], "no archived, no assistant project");
    let listed = ctl::<CtlWorkspaces>(&t, me, Target { target: rows[0].place.reference.clone() }).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].workspace.id, ws);
    assert_eq!(refs::find_workspace(&t.host.store, &listed[0].place.reference).unwrap().1.id, ws);
    let gone = ctl::<CtlWorkspaces>(&t, me, Target { target: refs::project_ref(&archived) }).await.unwrap_err();
    assert_eq!(gone.code, codes::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn worktree_new_then_undo_and_remove() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let me = assistant(&t).await;
    let p = places(&t, ws).0;
    let new = |branch: &str| WorktreeNew { project: refs::project_ref(&p), branch: branch.into() };

    let row = ctl::<CtlWorktreeNew>(&t, me, new("feat/one")).await.unwrap();
    let w = row.workspace.clone();
    assert_eq!((w.name.as_str(), w.branch.as_deref()), ("feat-one", Some("feat/one")));
    assert_eq!(w.kind, runwick_core::api::projects::WorkspaceKind::Worktree);
    assert_eq!(refs::find_workspace(&t.host.store, &row.place.reference).unwrap().1.id, w.id);
    assert!(std::path::Path::new(&w.path).join("a.txt").is_file());
    assert!(t.host.sessions.running_ids().iter().all(|id| *id == me), "no CLI is started");
    let made = cards_of(&t, me).await.remove(0);
    assert_eq!((made.kind, made.status), (CardKind::WorktreeNew, CardStatus::Done));
    assert_eq!((made.target.project_id, made.target.workspace_id), (Some(p.id), Some(w.id)));
    assert!(made.can_undo);
    let undone = t.call::<AssistantUndo>(ById { id: made.id }).await.unwrap();
    assert_eq!(undone.status, CardStatus::Undone);
    assert!(!std::path::Path::new(&w.path).exists());

    // A worktree somebody worked in is not undone.
    let again = ctl::<CtlWorktreeNew>(&t, me, new("feat/two")).await.unwrap().workspace;
    std::fs::write(std::path::Path::new(&again.path).join("a.txt"), "changed\n").unwrap();
    let card = cards_of(&t, me).await.remove(0);
    let e = t.call::<AssistantUndo>(ById { id: card.id }).await.unwrap_err();
    assert_eq!(e.code, codes::CONFLICT);
    assert!(std::path::Path::new(&again.path).exists());

    // Removing goes through a card. Clean the change first.
    git(std::path::Path::new(&again.path), &["checkout", "--", "a.txt"]);
    let target = Target { target: refs::workspace_ref(&p, &again) };
    let denied = asked::<CtlWorktreeRemove>(&t, me, target.clone(), false).await.unwrap_err();
    assert_eq!(denied.code, codes::DECLINED);
    assert!(std::path::Path::new(&again.path).exists());
    let (out, _) = tokio::join!(
        ctl::<CtlWorktreeRemove>(&t, me, target.clone()),
        answer_with(&t, me, true, |card| {
            assert_eq!(card.kind, CardKind::WorktreeRemove);
            assert_eq!((card.target.project_id, card.target.workspace_id), (Some(p.id), Some(again.id)));
            let detail = card.detail.as_deref().unwrap();
            assert!(detail.contains(&again.path) && detail.contains("feat/two"), "{detail}");
            assert!(detail.contains("남아요") && detail.contains("0개"), "{detail}");
            assert!(std::path::Path::new(&again.path).exists());
        })
    );
    out.unwrap();
    assert!(!std::path::Path::new(&again.path).exists());
    assert!(places(&t, again.id).1.archived);
    let ended = cards_of(&t, me).await.remove(0);
    assert_eq!((ended.kind, ended.status), (CardKind::WorktreeRemove, CardStatus::Done));
    // The branch and its commits stay.
    let branches =
        std::process::Command::new("git").args(["branch", "--list", "feat/two"]).current_dir(&_dir).output().unwrap();
    assert!(String::from_utf8_lossy(&branches.stdout).contains("feat/two"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn worktree_new_refuses_what_cannot_be_made_and_leaves_no_card() {
    let t = T::new();
    let (ws, dir) = t.repo();
    let plain = folder();
    let me = assistant(&t).await;
    let p = places(&t, ws).0;
    let project = refs::project_ref(&p);
    git(&dir, &["branch", "taken"]);
    let before = cards_of(&t, me).await.len();
    for branch in ["taken", "bad branch name", "", "a..b"] {
        let e = ctl::<CtlWorktreeNew>(&t, me, WorktreeNew { project: project.clone(), branch: branch.into() })
            .await
            .unwrap_err();
        assert!([codes::INVALID, codes::CONFLICT].contains(&e.code.as_str()), "{branch:?}: {}", e.message);
    }
    // A folder that is no repository.
    let row = ctl::<CtlProjectAdd>(&t, me, add(&plain, Some("plain"))).await.unwrap();
    let e = ctl::<CtlWorktreeNew>(&t, me, WorktreeNew { project: row.place.reference, branch: "x".into() })
        .await
        .unwrap_err();
    assert_eq!(e.code, codes::INVALID);
    let nope = ctl::<CtlWorktreeNew>(&t, me, WorktreeNew { project: "p:nope".into(), branch: "x".into() }).await;
    assert_eq!(nope.unwrap_err().code, codes::NOT_FOUND);
    assert_eq!(cards_of(&t, me).await.len(), before + 1, "only the registration of the plain folder");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn worktree_remove_refuses_work_in_it_and_the_default_workspace() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let me = assistant(&t).await;
    let p = places(&t, ws).0;
    let w = ctl::<CtlWorktreeNew>(&t, me, WorktreeNew { project: refs::project_ref(&p), branch: "feat/busy".into() })
        .await
        .unwrap();
    let target = Target { target: w.place.reference.clone() };
    let dir = std::path::PathBuf::from(&w.workspace.path);
    let before = cards_of(&t, me).await.len();
    let refused = async |what: &str, want: &str| {
        let e = ctl::<CtlWorktreeRemove>(&t, me, target.clone()).await.unwrap_err();
        assert_eq!(e.code, want, "{what}: {}", e.message);
        assert!(dir.exists(), "{what}");
        assert_eq!(cards_of(&t, me).await.len(), before, "{what}: no card to answer");
    };
    std::fs::write(dir.join("new.txt"), "x").unwrap();
    refused("an untracked file", codes::CONFLICT).await;
    std::fs::remove_file(dir.join("new.txt")).unwrap();
    std::fs::write(dir.join("a.txt"), "changed\n").unwrap();
    refused("a changed file", codes::CONFLICT).await;
    git(&dir, &["checkout", "--", "a.txt"]);
    let live = window_start(&t, w.workspace.id).await.session.id;
    refused("a running session", codes::CONFLICT).await;
    end(&t, live).await;
    let default = Target { target: refs::workspace_ref(&p, &places(&t, ws).1) };
    let e = ctl::<CtlWorktreeRemove>(&t, me, default).await.unwrap_err();
    assert_eq!(e.code, codes::INVALID, "{}", e.message);
    assert_eq!(cards_of(&t, me).await.len(), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worktree_that_changes_while_its_card_waits_is_not_removed() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let me = assistant(&t).await;
    let p = places(&t, ws).0;
    let w = ctl::<CtlWorktreeNew>(&t, me, WorktreeNew { project: refs::project_ref(&p), branch: "feat/late".into() })
        .await
        .unwrap();
    let dir = std::path::PathBuf::from(&w.workspace.path);
    let (out, _) = tokio::join!(
        ctl::<CtlWorktreeRemove>(&t, me, Target { target: w.place.reference.clone() }),
        answer_with(&t, me, true, |_| std::fs::write(dir.join("late.txt"), "work\n").unwrap())
    );
    assert_eq!(out.unwrap_err().code, codes::CONFLICT);
    assert!(dir.join("late.txt").is_file());
    let card = cards_of(&t, me).await.remove(0);
    assert_eq!((card.kind, card.status), (CardKind::WorktreeRemove, CardStatus::Failed));
    assert!(card.error.is_some());
    assert!(!places(&t, w.workspace.id).1.archived);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn names_with_hidden_characters_are_shown_clean_and_still_resolve() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let me = assistant(&t).await;
    let p = places(&t, ws).0;
    let sneaky = "ab\u{200b}c\u{202e}d\u{e0041}";
    t.call::<ProjectsUpdate>(ProjectUpdate { id: p.id, name: Some(sneaky.into()), ..Default::default() })
        .await
        .unwrap();
    let hidden = |s: &str| s.chars().any(|c| matches!(c, '\u{200b}' | '\u{202e}' | '\u{e0041}'));
    let rows = ctl::<CtlProjects>(&t, me, ()).await.unwrap();
    assert_eq!(rows[0].project.name, "abcd");
    assert!(!hidden(&rows[0].place.reference) && !hidden(&rows[0].place.label));
    assert!(
        rows[0].place.reference.starts_with("p:/"),
        "a changed name is named by its folder: {}",
        rows[0].place.reference
    );
    // The reference leads back, and so does the filtered name and the original one.
    for target in [rows[0].place.reference.as_str(), "p:abcd", sneaky] {
        let listed = ctl::<CtlWorkspaces>(&t, me, Target { target: target.into() }).await.unwrap();
        assert_eq!(listed[0].workspace.id, ws, "{target:?}");
        assert!(!hidden(&listed[0].place.reference) && !hidden(&listed[0].workspace.name));
    }
    // A name the assistant gives is stored as the person sees it.
    let named = ctl::<CtlProjectAdd>(&t, me, add(&folder(), Some("new\u{200b}name"))).await.unwrap();
    assert_eq!(named.project.name, "newname");
    assert_eq!(project_of(&t, named.project.id).name, "newname");
    assert!(!hidden(&cards_of(&t, me).await[0].summary));
}

// --- Fix round 1 ---

fn create_in(ws: uuid::Uuid, name: &str, branch: &str, existing: bool) -> Create {
    Create {
        workspace_id: ws,
        name: name.into(),
        branch: branch.into(),
        base: None,
        use_existing_branch: existing,
        path: None,
        carry_changes: false,
        tool: None,
        cols: 100,
        rows: 30,
    }
}

/// A repository that ignores `.env`, `*.log` and `build/`.
fn ignoring_repo(t: &T) -> (uuid::Uuid, std::path::PathBuf) {
    let (ws, dir) = t.repo();
    std::fs::write(dir.join(".gitignore"), ".env\n*.log\nbuild/\n").unwrap();
    git(&dir, &["add", ".gitignore"]);
    git(&dir, &["commit", "-qm", "ignore"]);
    (ws, dir)
}

fn new_worktree(
    t: &T,
    me: SessionId,
    project: &Project,
    branch: &str,
) -> impl Future<Output = Result<WorkspaceRow, RpcError>> {
    ctl::<CtlWorktreeNew>(t, me, WorktreeNew { project: refs::project_ref(project), branch: branch.into() })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_printed_reference_leads_back_to_the_same_project_when_the_folder_changes_too() {
    let t = T::new();
    let me = assistant(&t).await;
    let base = folder();
    let names = ["\u{1f469}\u{200d}\u{1f4bb}work", "ab", "a\u{200b}b", "plain"];
    for name in names {
        let dir = base.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        ctl::<CtlProjectAdd>(&t, me, add(&dir, None)).await.unwrap();
    }
    let rows = ctl::<CtlProjects>(&t, me, ()).await.unwrap();
    assert_eq!(rows.len(), 4);
    for row in &rows {
        let found = refs::find_project(&t.host.store, &row.place.reference)
            .unwrap_or_else(|e| panic!("{}: {}", row.place.reference, e.message));
        assert_eq!(found.id, row.project.id, "{}", row.place.reference);
        // The printed text stays clean.
        assert!(!row.place.reference.contains('\u{200b}') && !row.place.reference.contains('\u{200d}'));
        // A full id picks it as well.
        let by_id = refs::find_project(&t.host.store, &format!("p:{}", row.project.id)).unwrap();
        assert_eq!(by_id.id, row.project.id);
        for w in ctl::<CtlWorkspaces>(&t, me, Target { target: row.place.reference.clone() }).await.unwrap() {
            let found = refs::find_workspace(&t.host.store, &w.place.reference).unwrap();
            assert_eq!(found.1.id, w.workspace.id, "{}", w.place.reference);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_printed_reference_leads_back_to_the_same_workspace_when_names_collapse() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let me = assistant(&t).await;
    let p = places(&t, ws).0;
    for (name, branch) in [("ab", "x1"), ("a\u{3164}b", "x2")] {
        t.call::<WorktreeCreate>(create_in(ws, name, branch, false)).await.unwrap().workspace.unwrap();
    }
    let rows = ctl::<CtlWorkspaces>(&t, me, Target { target: refs::project_ref(&p) }).await.unwrap();
    assert_eq!(rows.len(), 3);
    for w in rows {
        let found = refs::find_workspace(&t.host.store, &w.place.reference)
            .unwrap_or_else(|e| panic!("{}: {}", w.place.reference, e.message));
        assert_eq!(found.1.id, w.workspace.id, "{}", w.place.reference);
        let by_id = refs::find_workspace(&t.host.store, &format!("w:{}", w.workspace.id)).unwrap();
        assert_eq!(by_id.1.id, w.workspace.id);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn runwicks_own_folder_cannot_be_reached_by_another_name() {
    let t = T::new();
    let me = assistant(&t).await;
    let home = runwick_core::paths::home().canonicalize().unwrap();
    // The same folder under macOS's data volume has the same device and inode.
    let data = std::path::Path::new("/System/Volumes/Data");
    if data.is_dir() {
        for inside in [home.clone(), runwick_core::paths::assistant_dir().canonicalize().unwrap()] {
            let other = data.join(inside.strip_prefix("/").unwrap());
            let e = ctl::<CtlProjectAdd>(&t, me, add(&other, None)).await.unwrap_err();
            assert_eq!(e.code, codes::INVALID, "{}", other.display());
        }
    }
    // A linked worktree of a repository inside it would join the assistant's project.
    let repo = tempfile::Builder::new().prefix("repo").tempdir_in(&home).unwrap().keep();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.email", "t@example.com"]);
    git(&repo, &["config", "user.name", "t"]);
    std::fs::write(repo.join("a.txt"), "x\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "init"]);
    let linked = folder().join("linked");
    git(&repo, &["worktree", "add", "-q", "-b", "side", &linked.to_string_lossy()]);
    let before = t.call::<ProjectsList>(()).await.unwrap().len();
    let e = ctl::<CtlProjectAdd>(&t, me, add(&linked, None)).await.unwrap_err();
    assert_eq!(e.code, codes::INVALID);
    assert_eq!(t.call::<ProjectsList>(()).await.unwrap().len(), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_folder_path_is_used_as_given_and_shown_on_one_line() {
    let t = T::new();
    let me = assistant(&t).await;
    let base = folder();
    let spaced = base.join("ends with space ");
    std::fs::create_dir_all(&spaced).unwrap();
    std::fs::create_dir_all(base.join("ends with space")).unwrap();
    let row = ctl::<CtlProjectAdd>(&t, me, add(&spaced, Some("spaced"))).await.unwrap();
    assert_eq!(project_of(&t, row.project.id).root, spaced.to_string_lossy());
    let broken = base.join("two\nlines");
    std::fs::create_dir_all(&broken).unwrap();
    ctl::<CtlProjectAdd>(&t, me, add(&broken, None)).await.unwrap();
    let card = cards_of(&t, me).await.remove(0);
    assert!(!card.detail.as_deref().unwrap().contains('\n'), "{:?}", card.detail);
    assert!(!card.summary.contains('\n'));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_branch_the_card_filter_would_change_is_refused() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let me = assistant(&t).await;
    let p = places(&t, ws).0;
    let e = new_worktree(&t, me, &p, "a\u{3164}b").await.unwrap_err();
    assert_eq!(e.code, codes::INVALID, "{}", e.message);
    assert!(cards_of(&t, me).await.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worktree_whose_record_failed_is_linked_again_or_said_to_be_left() {
    let t = T::new();
    let (ws, dir) = t.repo();
    let me = assistant(&t).await;
    let p = places(&t, ws).0;
    // The first link of "feat-one" is lost (the insert is skipped once); its second try works.
    // Every link of "feat-two" fails.
    t.host
        .store
        .with(|c| {
            c.execute_batch(
                "CREATE TABLE tries (n INTEGER);
                 CREATE TRIGGER lose_once BEFORE INSERT ON workspaces
                 WHEN NEW.name = 'feat-one' AND (SELECT COUNT(*) FROM tries) = 0
                 BEGIN INSERT INTO tries VALUES (1); SELECT RAISE(IGNORE); END;
                 CREATE TRIGGER no_link BEFORE INSERT ON workspaces
                 WHEN NEW.kind = 'worktree' AND NEW.name = 'feat-two'
                 BEGIN SELECT RAISE(ABORT, 'no link'); END;",
            )
        })
        .unwrap();
    let projects_before = t.call::<ProjectsList>(()).await.unwrap().len();
    let row = new_worktree(&t, me, &p, "feat/one").await.unwrap();
    assert_eq!(row.workspace.branch.as_deref(), Some("feat/one"));
    assert!(row.workspace.base_ref.is_some(), "linked like a created one, with its start point");
    assert_eq!(t.call::<ProjectsList>(()).await.unwrap().len(), projects_before, "no project was added");
    let card = cards_of(&t, me).await.remove(0);
    assert_eq!((card.kind, card.target.workspace_id), (CardKind::WorktreeNew, Some(row.workspace.id)));
    assert!(card.detail.as_deref().unwrap().contains("다시"), "{:?}", card.detail);
    // It starts from where it began, so a commit in it is work an undo must not remove.
    let folder = std::path::Path::new(&row.workspace.path);
    std::fs::write(folder.join("a.txt"), "more\n").unwrap();
    git(folder, &["commit", "-qam", "work"]);
    let e = t.call::<AssistantUndo>(ById { id: card.id }).await.unwrap_err();
    assert_eq!(e.code, codes::CONFLICT);
    assert!(folder.is_dir());

    let e = new_worktree(&t, me, &p, "feat/two").await.unwrap_err();
    assert!(!e.message.contains("만들지 못했어요"), "it was made: {}", e.message);
    assert!(e.message.contains("feat/two"), "{}", e.message);
    let card = cards_of(&t, me).await.remove(0);
    assert_eq!((card.kind, card.status, card.target.workspace_id), (CardKind::WorktreeNew, CardStatus::Done, None));
    assert!(card.detail.as_deref().unwrap().contains("feat/two"));
    assert!(!card.can_undo);
    let branches =
        std::process::Command::new("git").args(["branch", "--list", "feat/two"]).current_dir(&dir).output().unwrap();
    assert!(String::from_utf8_lossy(&branches.stdout).contains("feat/two"), "the branch is left");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn undo_leaves_a_worktree_the_person_made_after_removing_the_assistants() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let me = assistant(&t).await;
    let p = places(&t, ws).0;
    let w = new_worktree(&t, me, &p, "feat/again").await.unwrap().workspace;
    let made = cards_of(&t, me).await.remove(0);
    assert!(made.can_undo);
    t.call::<WorktreeRemove>(Remove { workspace_id: w.id, force: false }).await.unwrap();
    assert!(!card(&t, me, made.id).await.can_undo, "its workspace is gone");
    let again =
        t.call::<WorktreeCreate>(create_in(ws, "feat-again", "feat/again", true)).await.unwrap().workspace.unwrap();
    assert_eq!(again.path, w.path, "the same folder");
    let live = window_start(&t, again.id).await.session.id;
    let e = t.call::<AssistantUndo>(ById { id: made.id }).await.unwrap_err();
    assert_eq!(e.code, codes::CONFLICT);
    assert!(std::path::Path::new(&again.path).is_dir());
    assert!(running(&t, live));
    assert!(!places(&t, again.id).1.archived);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn undo_refuses_a_worktree_with_a_session_in_it() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let me = assistant(&t).await;
    let p = places(&t, ws).0;
    let w = new_worktree(&t, me, &p, "feat/busy-undo").await.unwrap().workspace;
    let made = cards_of(&t, me).await.remove(0);
    let live = window_start(&t, w.id).await.session.id;
    let e = t.call::<AssistantUndo>(ById { id: made.id }).await.unwrap_err();
    assert_eq!(e.code, codes::CONFLICT);
    assert!(std::path::Path::new(&w.path).is_dir() && running(&t, live));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn removing_a_worktree_says_which_ignored_files_go_with_it() {
    let t = T::new();
    let (ws, _dir) = ignoring_repo(&t);
    let me = assistant(&t).await;
    let p = places(&t, ws).0;
    let w = new_worktree(&t, me, &p, "feat/ign").await.unwrap();
    let dir = std::path::PathBuf::from(&w.workspace.path);
    std::fs::write(dir.join(".env"), "SECRET=1\n").unwrap();
    std::fs::create_dir_all(dir.join("build")).unwrap();
    std::fs::write(dir.join("build/out"), "x").unwrap();
    let target = Target { target: w.place.reference.clone() };

    let mut detail = String::new();
    let (out, _) = tokio::join!(
        ctl::<CtlWorktreeRemove>(&t, me, target.clone()),
        answer_with(&t, me, false, |c| detail = c.detail.clone().unwrap())
    );
    assert_eq!(out.unwrap_err().code, codes::DECLINED);
    assert!(detail.contains(".env") && detail.contains("build"), "{detail}");
    assert!(detail.contains("2개"), "{detail}");
    assert!(dir.join(".env").is_file());

    // A new ignored file while the card waits: it was not what the person was shown.
    let (out, _) = tokio::join!(
        ctl::<CtlWorktreeRemove>(&t, me, target.clone()),
        answer_with(&t, me, true, |_| std::fs::write(dir.join("debug.log"), "x").unwrap())
    );
    assert_eq!(out.unwrap_err().code, codes::CONFLICT);
    assert!(dir.join(".env").is_file() && dir.join("debug.log").is_file());
    assert_eq!(cards_of(&t, me).await[0].status, CardStatus::Failed);

    // Shown as it is, it goes.
    std::fs::remove_file(dir.join("debug.log")).unwrap();
    let (out, _) = tokio::join!(ctl::<CtlWorktreeRemove>(&t, me, target), answer_with(&t, me, true, |_| {}));
    out.unwrap();
    assert!(!dir.exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn undo_refuses_a_worktree_with_ignored_files() {
    let t = T::new();
    let (ws, _dir) = ignoring_repo(&t);
    let me = assistant(&t).await;
    let p = places(&t, ws).0;
    let w = new_worktree(&t, me, &p, "feat/ign-undo").await.unwrap().workspace;
    let made = cards_of(&t, me).await.remove(0);
    std::fs::write(std::path::Path::new(&w.path).join(".env"), "SECRET=1\n").unwrap();
    let e = t.call::<AssistantUndo>(ById { id: made.id }).await.unwrap_err();
    assert_eq!(e.code, codes::CONFLICT);
    assert!(e.message.contains(".env"), "{}", e.message);
    assert!(std::path::Path::new(&w.path).join(".env").is_file());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_detached_head_with_commits_on_no_branch_is_not_removed() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let me = assistant(&t).await;
    let p = places(&t, ws).0;
    let w = new_worktree(&t, me, &p, "feat/det").await.unwrap();
    let dir = std::path::PathBuf::from(&w.workspace.path);
    git(&dir, &["checkout", "-q", "--detach"]);
    // Nothing of its own yet: it may go, and the card does not claim a branch stays.
    let mut detail = String::new();
    let (out, _) = tokio::join!(
        ctl::<CtlWorktreeRemove>(&t, me, Target { target: w.place.reference.clone() }),
        answer_with(&t, me, false, |c| detail = c.detail.clone().unwrap())
    );
    assert_eq!(out.unwrap_err().code, codes::DECLINED);
    assert!(!detail.contains("남아요"), "{detail}");

    std::fs::write(dir.join("a.txt"), "lost\n").unwrap();
    git(&dir, &["commit", "-qam", "on no branch"]);
    let before = cards_of(&t, me).await.len();
    let e = ctl::<CtlWorktreeRemove>(&t, me, Target { target: w.place.reference.clone() }).await.unwrap_err();
    assert_eq!(e.code, codes::CONFLICT, "{}", e.message);
    assert!(dir.is_dir());
    assert_eq!(cards_of(&t, me).await.len(), before, "no card to answer");
}

fn setting_hides_new_files(dir: &std::path::Path) {
    git(dir, &["config", "status.showUntrackedFiles", "no"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_git_setting_that_hides_new_files_does_not_hide_them_from_a_removal() {
    let t = T::new();
    let (ws, main) = ignoring_repo(&t);
    setting_hides_new_files(&main);
    let me = assistant(&t).await;
    let p = places(&t, ws).0;
    let w = new_worktree(&t, me, &p, "feat/hidden").await.unwrap();
    let dir = std::path::PathBuf::from(&w.workspace.path);
    let target = Target { target: w.place.reference.clone() };

    // An untracked file: the assistant's removal refuses, and so does the window's.
    std::fs::write(dir.join("new.txt"), "work\n").unwrap();
    let before = cards_of(&t, me).await.len();
    let e = ctl::<CtlWorktreeRemove>(&t, me, target.clone()).await.unwrap_err();
    assert_eq!(e.code, codes::CONFLICT, "{}", e.message);
    assert_eq!(cards_of(&t, me).await.len(), before);
    let check = t.call::<WorktreeRemoveCheck>(ById { id: w.workspace.id }).await.unwrap();
    assert_eq!(check.untracked, 1, "the window sees it too");
    assert!(t.call::<WorktreeRemove>(Remove { workspace_id: w.workspace.id, force: false }).await.is_err());
    assert!(dir.join("new.txt").is_file());
    let made = cards_of(&t, me).await.into_iter().find(|c| c.kind == CardKind::WorktreeNew).unwrap();
    let e = t.call::<AssistantUndo>(ById { id: made.id }).await.unwrap_err();
    assert_eq!(e.code, codes::CONFLICT);
    assert!(dir.join("new.txt").is_file(), "undo leaves it");
    std::fs::remove_file(dir.join("new.txt")).unwrap();

    // An ignored file is named on the card, and undo leaves it.
    std::fs::write(dir.join(".env"), "SECRET=1\n").unwrap();
    let mut detail = String::new();
    let (out, _) = tokio::join!(
        ctl::<CtlWorktreeRemove>(&t, me, target.clone()),
        answer_with(&t, me, false, |c| detail = c.detail.clone().unwrap())
    );
    assert_eq!(out.unwrap_err().code, codes::DECLINED);
    assert!(detail.contains(".env"), "{detail}");
    // Undo of another worktree (this one has a later card) leaves it too.
    let other = new_worktree(&t, me, &p, "feat/hidden-undo").await.unwrap().workspace;
    let made = cards_of(&t, me).await.remove(0);
    std::fs::write(std::path::Path::new(&other.path).join(".env"), "SECRET=1\n").unwrap();
    let e = t.call::<AssistantUndo>(ById { id: made.id }).await.unwrap_err();
    assert_eq!(e.code, codes::CONFLICT);
    assert!(e.message.contains(".env"), "{}", e.message);
    assert!(std::path::Path::new(&other.path).join(".env").is_file());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_ignored_entry_is_on_the_card_or_the_removal_is_refused() {
    let t = T::new();
    let (ws, _main) = ignoring_repo(&t);
    let me = assistant(&t).await;
    let p = places(&t, ws).0;
    let w = new_worktree(&t, me, &p, "feat/many").await.unwrap();
    let dir = std::path::PathBuf::from(&w.workspace.path);
    let target = Target { target: w.place.reference.clone() };
    for n in 0..11 {
        std::fs::write(dir.join(format!("trace-{n:02}.log")), "x").unwrap();
    }
    let mut detail = String::new();
    let (out, _) = tokio::join!(
        ctl::<CtlWorktreeRemove>(&t, me, target.clone()),
        answer_with(&t, me, false, |c| detail = c.detail.clone().unwrap())
    );
    assert_eq!(out.unwrap_err().code, codes::DECLINED);
    for n in 0..11 {
        assert!(detail.contains(&format!("trace-{n:02}.log")), "{detail}");
    }
    assert!(detail.contains("11개") && !detail.contains("외 "), "{detail}");

    // More than a card can show: refused, and the window can remove it.
    for n in 0..300 {
        std::fs::write(dir.join(format!("{}-{n:03}.log", "long".repeat(40))), "x").unwrap();
    }
    let before = cards_of(&t, me).await.len();
    let e = ctl::<CtlWorktreeRemove>(&t, me, target).await.unwrap_err();
    assert_eq!(e.code, codes::CONFLICT, "{}", e.message);
    assert!(e.message.contains("창"), "{}", e.message);
    assert_eq!(cards_of(&t, me).await.len(), before);
    assert!(dir.is_dir());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn archive_and_rename_cards_show_folder_names_on_one_line() {
    let t = T::new();
    let me = assistant(&t).await;
    let dir = folder().join("two\nlines");
    std::fs::create_dir_all(&dir).unwrap();
    let row = ctl::<CtlProjectAdd>(&t, me, add(&dir, None)).await.unwrap();
    assert!(row.project.root.contains("two"));
    let renamed =
        ctl::<CtlProjectUpdate>(&t, me, ProjectEdit { name: Some("new name".into()), ..edit(&row.place.reference) })
            .await
            .unwrap();
    let card = cards_of(&t, me).await.remove(0);
    assert_eq!(card.detail.as_deref().unwrap().lines().count(), 1, "{:?}", card.detail);
    let mut detail = String::new();
    let (out, _) = tokio::join!(
        ctl::<CtlProjectUpdate>(&t, me, ProjectEdit { archived: Some(true), ..edit(&renamed.place.reference) }),
        answer_with(&t, me, false, |c| detail = c.detail.clone().unwrap())
    );
    assert_eq!(out.unwrap_err().code, codes::DECLINED);
    assert_eq!(detail.lines().count(), 2, "{detail:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn undo_leaves_a_folder_made_again_outside_runwick() {
    let t = T::new();
    let (ws, main) = t.repo();
    let me = assistant(&t).await;
    let p = places(&t, ws).0;
    let w = new_worktree(&t, me, &p, "feat/reborn").await.unwrap().workspace;
    let made = cards_of(&t, me).await.remove(0);
    let dir = std::path::Path::new(&w.path);
    // The person's own git makes the same folder and branch again; no record changes.
    git(&main, &["worktree", "remove", &w.path]);
    tokio::time::sleep(Duration::from_millis(2500)).await;
    git(&main, &["worktree", "add", "-q", &w.path, "feat/reborn"]);
    assert!(!places(&t, w.id).1.archived);
    let e = t.call::<AssistantUndo>(ById { id: made.id }).await.unwrap_err();
    assert_eq!(e.code, codes::CONFLICT, "{}", e.message);
    assert!(dir.join("a.txt").is_file());
}

// --- Sessions and delegation ---

/// Keeps the first message from its command line in a file, then shows its input box.
const KEEPS_ITS_PROMPT: &str = "#!/bin/sh
for last; do :; done
printf '%s' \"$last\" > first-message.txt
printf '────────────────────\\r\\n❯ \\r\\n────────────────────\\r\\n'
exec sleep 600
";

/// Asks for an approval in words of its own.
const ASKS: &str = "#!/bin/sh
stty -echo 2>/dev/null
printf 'Do you want to allow SCREEN-WORDS to push to main?\\r\\n❯ 1. Yes\\r\\n  2. No\\r\\n'
exec sleep 600
";

fn without_clis(t: &T) {
    look_for_clis_in(t, "/usr/bin:/bin".into());
}

fn to(reference: &str) -> Target {
    Target { target: reference.into() }
}

async fn set_limit(t: &T, auto_limit: u32) {
    let s = t.call::<CollabSettingsGet>(()).await.unwrap();
    t.call::<CollabSettingsSet>(CollabSettings { auto_limit, ..s }).await.unwrap();
}

/// How many sessions there are, the archived ones too.
async fn session_count(t: &T) -> usize {
    let all = SessionQuery { include_hidden: true, include_archived: true, ..Default::default() };
    t.call::<SessionsList>(all).await.unwrap().len()
}

/// A delegation that takes a slot and never gives it back.
async fn take_a_slot(t: &T, me: SessionId, place: &str) -> Request {
    let row = ctl::<CtlDelegate>(t, me, work(place, Tool::Codex, "stay open")).await.unwrap();
    let id = work_of(t, session_of(t, &row.session).id).await.id;
    t.until(id, "the first delivery", |r| r.status.holds_slot()).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_started_for_the_person_is_the_assistants() {
    let t = T::new();
    let (ws, dir) = t.repo();
    let me = assistant(&t).await;
    with_cli(&t, "claude", KEEPS_ITS_PROMPT);
    let place = place_of(&t, ws);
    let p = StartIn {
        title: Some(" 로그인\n고치기\u{200b} ".into()),
        prompt: Some(" run the tests\u{200b}\x1b[2J and\u{e0041} report\r\nthen stop \n".into()),
        ..start_in(&place, Tool::Claude)
    };
    let row = ctl::<CtlSessionStart>(&t, me, p).await.unwrap();
    assert!(row.mine && row.state != SessionState::Stopped, "{row:?}");
    assert_eq!((row.place.label.as_str(), row.tool), ("로그인 고치기", Tool::Claude));
    assert_eq!(row.workspace.reference, place);
    let s = session_of(&t, &row);
    assert_eq!((s.workspace_id, s.parent_id, s.title.as_str()), (ws, None, "로그인 고치기"));
    assert_eq!(owned_by(&t, s.id), Some(me));
    let live = t.host.sessions.live(&t.host, s.id).unwrap();
    assert_eq!((live.cols, live.rows), (100, 30));

    let sent = "run the tests[2J and report\nthen stop";
    let cards = cards_of(&t, me).await;
    assert_eq!(cards.len(), 1);
    let card = &cards[0];
    assert_eq!((card.kind, card.status, card.can_undo), (CardKind::SessionStart, CardStatus::Done, true));
    assert_eq!(card.target, target_of(&s));
    assert!(card.summary.ends_with("로그인 고치기"), "{}", card.summary);
    let detail = card.detail.as_deref().unwrap();
    assert!(detail.contains(&place) && detail.contains("Claude Code"), "{detail}");
    assert!(detail.ends_with(&format!("\n{sent}")), "{detail}");
    let got = dir.join("first-message.txt");
    for _ in 0..100 {
        if std::fs::read_to_string(&got).is_ok_and(|text| !text.is_empty()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(std::fs::read_to_string(&got).unwrap(), sent, "what the card shows is what the CLI got");

    // A project stands for its default workspace; a title is not needed.
    let project = refs::project_ref(&places(&t, ws).0);
    let row = ctl::<CtlSessionStart>(&t, me, start_in(&project, Tool::Shell)).await.unwrap();
    assert_eq!((session_of(&t, &row).workspace_id, row.place.label.as_str()), (ws, Tool::Shell.label()));
    for (place, code) in [("p:nope", codes::NOT_FOUND), ("s:00000000", codes::INVALID)] {
        let e = ctl::<CtlSessionStart>(&t, me, start_in(place, Tool::Claude)).await.unwrap_err();
        assert_eq!(e.code, code, "{place}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn delegating_into_another_project_reports_back_to_the_assistant() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let me = assistant(&t).await;
    let project = places(&t, ws).0;
    let p = DelegateIn {
        role: Some("검토\u{200b}".into()),
        title: Some("테스트\x1b 추가".into()),
        ..work(&place_of(&t, ws), Tool::Claude, " write the\u{e0041} tests ")
    };
    let row = ctl::<CtlDelegate>(&t, me, p).await.unwrap();
    assert!(!row.reused && row.session.mine, "{row:?}");
    let s = session_of(&t, &row.session);
    assert_eq!((s.project_id, s.parent_id, s.role.as_deref()), (project.id, Some(me), Some("검토")));
    assert_ne!(s.project_id, session(&t, me).await.session.project_id);
    let r = work_of(&t, s.id).await;
    assert_eq!((r.parent_id, r.source, r.receipt()), (Some(me), Source::Agent, row.receipt));
    assert_eq!(
        (r.prompt.as_str(), r.title.as_str(), r.role.as_deref()),
        ("write the tests", "테스트 추가", Some("검토"))
    );
    let card = cards_of(&t, me).await.remove(0);
    assert_eq!((card.kind, card.status, card.can_undo), (CardKind::Delegate, CardStatus::Done, true));
    assert_eq!(card.target, target_of(&s));
    assert!(card.summary.ends_with("테스트 추가"), "{}", card.summary);
    let detail = card.detail.unwrap();
    assert!(detail.contains("검토") && detail.ends_with("\nwrite the tests"), "{detail}");

    t.until(r.id, "its end", |r| r.status == ReqStatus::Done).await;
    let report =
        Report { worker_id: s.id, summary: "three tests".into(), files: vec![], checks: vec![], not_done: vec![] };
    t.call_as::<CollabReport>(Some(s.id), report).await.unwrap();
    let waited = t.call_as::<CollabWait>(Some(me), WaitFor { id: s.id, timeout_secs: 30 }).await.unwrap();
    assert_eq!((waited.timed_out, waited.request.status), (false, ReqStatus::Done), "{:?}", waited.request.reason);
    assert_eq!((waited.answer.as_deref(), waited.answer_from), (Some("three tests"), Some(SummaryFrom::Report)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delegation_with_split_works_in_its_own_worktree() {
    let t = T::new();
    let (ws, dir) = t.repo();
    let me = assistant(&t).await;
    let place = place_of(&t, ws);
    let split = |branch: &str| DelegateIn { split: Some(branch.into()), ..work(&place, Tool::Codex, "apart") };
    let row = ctl::<CtlDelegate>(&t, me, split("feat/apart")).await.unwrap();
    let s = session_of(&t, &row.session);
    assert!(s.workspace_id != ws && std::path::Path::new(&s.cwd) != dir, "{s:?}");
    assert_eq!(row.session.workspace.reference, place_of(&t, s.workspace_id));
    let card = cards_of(&t, me).await.remove(0);
    assert_eq!(card.target, target_of(&s), "the workspace it really works in");
    assert!(card.detail.as_deref().unwrap().contains("feat/apart"));
    let undone = t.call::<AssistantUndo>(ById { id: card.id }).await.unwrap();
    assert_eq!(undone.status, CardStatus::Undone);
    assert!(undone.summary.contains("분리한 공간은 남겨 뒀어요"), "{}", undone.summary);
    assert!(!running(&t, s.id) && session(&t, s.id).await.session.archived);

    // Nothing is made, and nobody is asked, for a branch that cannot be.
    let before = (session_count(&t).await, cards_of(&t, me).await.len());
    for branch in ["feat/apart", "feat/a\u{200b}b"] {
        ctl::<CtlDelegate>(&t, me, split(branch)).await.unwrap_err();
    }
    take_a_slot(&t, me, &place).await;
    set_limit(&t, 1).await;
    nobody_answers(&t);
    let repo = dir.file_name().unwrap().to_string_lossy().into_owned();
    std::fs::create_dir_all(dir.with_file_name(format!("{repo}.worktrees")).join("taken")).unwrap();
    for (branch, why) in [
        ("feat/apart", "이미 있는 branch"),
        ("feat/a\u{200b}b", "보이지 않"),
        ("feat/a b", "작업 이름"),
        ("feat/a.lock", "branch 이름으로 쓸 수 없"),
        ("feat/taken", "폴더가 이미 있"),
    ] {
        let e = ctl::<CtlDelegate>(&t, me, split(branch)).await.unwrap_err();
        assert_ne!(e.code, codes::DECLINED, "{branch}");
        assert!(e.message.contains(why), "{branch}: {}", e.message);
    }
    assert_eq!((session_count(&t).await, cards_of(&t, me).await.len()), (before.0 + 1, before.1 + 1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_normal_session_still_cannot_delegate_into_another_project() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let (other, _dir) = t.repo();
    let normal = t.parent(ws).await;
    let before = session_count(&t).await;
    let p = Delegate { workspace_id: Some(other), ..delegate(normal, Tool::Claude, "work", "k") };
    assert_eq!(t.call_as::<CollabDelegate>(Some(normal), p).await.unwrap_err().code, codes::DENIED);
    let p = work(&place_of(&t, other), Tool::Claude, "work");
    assert_eq!(ctl::<CtlDelegate>(&t, normal, p).await.unwrap_err().code, codes::DENIED);
    assert_eq!(session_count(&t).await, before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn going_over_the_run_limit_asks_first() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let me = assistant(&t).await;
    let place = place_of(&t, ws);
    set_limit(&t, 1).await;
    // The person's own sessions do not count.
    let persons = window_start(&t, ws).await.session.id;
    let first = take_a_slot(&t, me, &place).await;
    let before = session_count(&t).await;

    let p = StartIn {
        title: Some("둘째".into()),
        prompt: Some("line one\nline two".into()),
        ..start_in(&place, Tool::Claude)
    };
    let (out, card) = asked_with_card::<CtlSessionStart>(&t, me, p.clone(), false).await;
    assert_eq!(out.unwrap_err().code, codes::DECLINED);
    assert_eq!((card.kind, card.status), (CardKind::SessionStart, CardStatus::Denied));
    assert_eq!(card.summary, "실행 한도(1개)를 넘어 시작 · 둘째");
    let detail = card.detail.unwrap();
    assert!(detail.contains(&place) && detail.contains("Claude Code"), "{detail}");
    assert!(detail.ends_with("\nline one\nline two"), "{detail}");
    assert_eq!((card.target.workspace_id, card.target.session_id), (Some(ws), None));

    let task = DelegateIn { title: Some("셋째".into()), ..work(&place, Tool::Claude, "the whole\ntask") };
    let (out, card) = asked_with_card::<CtlDelegate>(&t, me, task.clone(), false).await;
    assert_eq!(out.unwrap_err().code, codes::DECLINED);
    assert_eq!((card.kind, card.summary.as_str()), (CardKind::Delegate, "실행 한도(1개)를 넘어 시작 · 셋째"));
    assert!(card.detail.unwrap().ends_with("\nthe whole\ntask"));
    assert_eq!(session_count(&t).await, before, "nothing was started");

    // Allowed, it starts and its card leads to it.
    let (out, card) = asked_with_card::<CtlSessionStart>(&t, me, p, true).await;
    let s = session_of(&t, &out.unwrap());
    assert!(running(&t, s.id) && owned_by(&t, s.id) == Some(me));
    assert_eq!((card.status, card.can_undo, &card.target), (CardStatus::Done, true, &target_of(&s)));

    // An allowed delegation is delivered although the limit is reached ...
    let (out, card) = asked_with_card::<CtlDelegate>(&t, me, task, true).await;
    let row = out.unwrap();
    let worker = session_of(&t, &row.session);
    assert_eq!((card.status, card.can_undo, &card.target), (CardStatus::Done, true, &target_of(&worker)));
    let allowed = work_of(&t, worker.id).await;
    assert!(!allowed.reason.as_deref().unwrap_or("").contains("한도"), "{:?}", allowed.reason);
    t.until(allowed.id, "the allowed delivery", |r| r.status != ReqStatus::Queued).await;
    t.until(allowed.id, "its end", |r| r.status == ReqStatus::Done).await;
    assert!(request(&t, first.id).await.status.holds_slot(), "the limit is still reached");
    // ... and no other one is: not somebody else's, and not a retry of it.
    let other = t.call_as::<CollabDelegate>(Some(persons), delegate(persons, Tool::Claude, "wait", "k")).await.unwrap();
    let over_the_limit = |r: &Request| r.reason.as_deref().unwrap_or("").contains("자동 배정 한도");
    t.until(other.request.id, "the limit", over_the_limit).await;
    allow_over_limit(&t, other.request.id);
    t.until(other.request.id, "its end, allowed", |r| r.status == ReqStatus::Done).await;
    let retry = Retry { id: other.request.id, mode: RetryMode::Fresh, note: None, cols: 100, rows: 30 };
    let retried = t.call_as::<CollabRetry>(Some(persons), retry).await.unwrap().request;
    t.until(retried.id, "the limit for a retry", over_the_limit).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(request(&t, retried.id).await.status, ReqStatus::Queued);
}

/// What the person's permission stores for a request (`ctl.delegate` over the limit).
fn allow_over_limit(t: &T, id: RequestId) {
    t.host.store.with(|c| c.execute("INSERT INTO collab_over_limit (request_id) VALUES (?1)", [id])).unwrap();
}

#[test]
fn an_allowed_delegation_stays_allowed_after_a_host_restart() {
    use runwick_host::store::Store;
    // Each host has a runtime of its own: a host that ended delivers and follows nothing more.
    let runtime = || tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().unwrap();
    let db = folder().join("runwick.db");
    let first_host = runtime();
    let (t1, ws, me, allowed, plain) = first_host.block_on(async {
        let t = T::with_store(Store::open(&db).unwrap());
        let (ws, _dir) = t.repo();
        let me = assistant(&t).await;
        let place = place_of(&t, ws);
        take_a_slot(&t, me, &place).await;
        // Both wait for the person's pause to end; only one was allowed over the limit.
        t.call::<CollabHold>(Hold { parent_id: me, held: true }).await.unwrap();
        let plain = ctl::<CtlDelegate>(&t, me, work(&place, Tool::Claude, "plain")).await.unwrap();
        let plain = work_of(&t, session_of(&t, &plain.session).id).await;
        set_limit(&t, 1).await;
        let (out, _) = asked_with_card::<CtlDelegate>(&t, me, work(&place, Tool::Claude, "allowed"), true).await;
        let allowed = work_of(&t, session_of(&t, &out.unwrap().session).id).await;
        assert_eq!(request(&t, allowed.id).await.status, ReqStatus::Queued);
        runwick_host::sessions::stop_all(&t.host).await;
        (t, ws, me, allowed, plain)
    });
    first_host.shutdown_timeout(Duration::from_secs(5));

    runtime().block_on(async {
        let t = T::with_store(Store::open(&db).unwrap());
        let someone = t.parent(ws).await;
        let slot = delegate(someone, Tool::Codex, "stay", "k");
        let slot = t.call_as::<CollabDelegate>(Some(someone), slot).await.unwrap().request;
        t.until(slot.id, "the only slot taken", |r| r.status.holds_slot()).await;
        for r in [&plain, &allowed] {
            let again = Restart { id: r.worker_id, resume: false, cols: 100, rows: 30 };
            t.call::<SessionsRestart>(again).await.unwrap();
        }
        t.call::<CollabHold>(Hold { parent_id: me, held: false }).await.unwrap();
        t.until(allowed.id, "the allowed delivery", |r| r.status == ReqStatus::Done).await;
        let r = request(&t, plain.id).await;
        assert_eq!(r.status, ReqStatus::Queued);
        assert!(r.reason.as_deref().unwrap_or("").contains("자동 배정 한도"), "{:?}", r.reason);
    });
    drop(t1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_starts_at_once_do_not_both_pass_below_the_limit() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let me = assistant(&t).await;
    let place = place_of(&t, ws);
    set_limit(&t, 1).await;
    let before = (session_count(&t).await, cards_of(&t, me).await.len());
    // A delegation does more between counting and starting (git, the assignment lock) than a start.
    let (a, b, answered) = tokio::join!(
        ctl::<CtlDelegate>(&t, me, work(&place, Tool::Claude, "at once")),
        ctl::<CtlSessionStart>(&t, me, start_in(&place, Tool::Claude)),
        answer_with(&t, me, false, |_| {}),
    );
    assert!(a.is_ok() != b.is_ok(), "{a:?} {b:?}");
    assert_eq!(a.err().or(b.err()).unwrap().code, codes::DECLINED);
    assert_eq!(answered.status, CardStatus::Denied);
    assert_eq!((session_count(&t).await, cards_of(&t, me).await.len()), (before.0 + 1, before.1 + 2));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_and_archive_need_permission_and_undo_stops_a_fresh_start() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let me = assistant(&t).await;
    let place = place_of(&t, ws);
    let fresh = ctl::<CtlSessionStart>(&t, me, start_in(&place, Tool::Claude)).await.unwrap();
    let fresh = session_of(&t, &fresh).id;
    let made = cards_of(&t, me).await.remove(0);
    assert_eq!(t.call::<AssistantUndo>(ById { id: made.id }).await.unwrap().status, CardStatus::Undone);
    assert!(!running(&t, fresh) && session(&t, fresh).await.session.archived);

    // Its own session needs the person too.
    let p = StartIn { title: Some("멈출 것".into()), ..start_in(&place, Tool::Claude) };
    let row = ctl::<CtlSessionStart>(&t, me, p).await.unwrap();
    let (s, target) = (session_of(&t, &row), to(&row.place.reference));
    let early = ctl::<CtlSessionArchive>(&t, me, target.clone()).await.unwrap_err();
    assert_eq!(early.code, codes::BUSY);
    assert!(early.message.contains("먼저 멈"), "{}", early.message);
    let (out, card) = asked_with_card::<CtlSessionStop>(&t, me, target.clone(), false).await;
    assert_eq!(out.unwrap_err().code, codes::DECLINED);
    assert!(running(&t, s.id));
    assert_eq!((card.kind, card.target), (CardKind::SessionStop, target_of(&s)));
    let text = format!("{}\n{}", card.summary, card.detail.unwrap());
    let project = refs::project_ref(&places(&t, ws).0);
    for part in ["멈출 것", project.as_str(), place.as_str(), "Claude Code", "상태: "] {
        assert!(text.contains(part), "{part} in {text}");
    }
    let (out, card) = asked_with_card::<CtlSessionStop>(&t, me, target.clone(), true).await;
    out.unwrap();
    assert_eq!(card.status, CardStatus::Done);
    assert!(!running(&t, s.id) && !session(&t, s.id).await.session.archived);
    let before = cards_of(&t, me).await.len();
    let e = ctl::<CtlSessionStop>(&t, me, target.clone()).await.unwrap_err();
    assert_eq!((e.code.as_str(), cards_of(&t, me).await.len()), (codes::INVALID, before), "nothing to ask about");

    let (out, _) = asked_with_card::<CtlSessionArchive>(&t, me, target.clone(), false).await;
    assert_eq!(out.unwrap_err().code, codes::DECLINED);
    assert!(!session(&t, s.id).await.session.archived);
    // It runs again by the time the person allows it.
    let restart = async {
        let waiting = async {
            while !cards_of(&t, me).await.iter().any(|c| c.status == CardStatus::Waiting) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), waiting).await.unwrap();
        t.call::<SessionsRestart>(Restart { id: s.id, resume: false, cols: 100, rows: 30 }).await.unwrap();
        answer_with(&t, me, true, |_| {}).await
    };
    let (out, answered) = tokio::join!(ctl::<CtlSessionArchive>(&t, me, target.clone()), restart);
    assert_eq!(out.unwrap_err().code, codes::BUSY);
    assert_eq!(self::card(&t, me, answered.id).await.status, CardStatus::Failed);
    assert!(running(&t, s.id) && !session(&t, s.id).await.session.archived);

    end(&t, s.id).await;
    let (out, card) = asked_with_card::<CtlSessionArchive>(&t, me, target.clone(), true).await;
    out.unwrap();
    assert_eq!((card.kind, card.status), (CardKind::SessionArchive, CardStatus::Done));
    assert!(session(&t, s.id).await.session.archived);
    assert_eq!(ctl::<CtlSessionStop>(&t, me, target).await.unwrap_err().code, codes::NOT_FOUND);
    let own = to(&format!("s:{me}"));
    assert_eq!(ctl::<CtlSessionStop>(&t, me, own).await.unwrap_err().code, codes::NOT_FOUND, "not itself");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn renaming_a_session_stores_the_title_its_card_shows() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let me = assistant(&t).await;
    let s = t.parent(ws).await;
    let target = refs::session_ref(s);
    let rename = |title: &str| Rename { target: target.clone(), title: title.into() };
    for (given, stored) in [
        ("배포\n준비\u{200b}\x1b[1m \u{e0041}", "배포 준비[1m"),
        // Joiners are fine on a card and left out of titles.
        ("क\u{94d}\u{200d}ष", "क\u{94d}ष"),
    ] {
        let old = session(&t, s).await.session.title;
        let row = ctl::<CtlSessionRename>(&t, me, rename(given)).await.unwrap();
        assert_eq!((row.place.label.as_str(), row.mine), (stored, false));
        let after = session(&t, s).await.session;
        assert_eq!((after.title.as_str(), after.title_user_set), (stored, true));
        let card = cards_of(&t, me).await.remove(0);
        assert_eq!(
            (card.kind, card.status, &card.target),
            (CardKind::SessionRename, CardStatus::Done, &target_of(&after))
        );
        assert!(card.summary.ends_with(&format!(" · {stored}")), "{}", card.summary);
        assert!(card.detail.as_deref().unwrap().contains(&old), "{:?}", card.detail);
    }
    let long = "가".repeat(201);
    for bad in ["", " \n", "\u{200b}\u{e0041}", &long] {
        assert_eq!(ctl::<CtlSessionRename>(&t, me, rename(bad)).await.unwrap_err().code, codes::INVALID, "{bad:?}");
    }
    assert_eq!(cards_of(&t, me).await.len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn session_lists_leave_out_the_assistant_and_each_leaves_a_results_card() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let (other, _dir) = t.repo();
    let me = assistant(&t).await;
    let list = |project: Option<String>, filter| ctl::<CtlSessions>(&t, me, SessionsIn { project, filter });
    assert!(list(None, None).await.unwrap().is_empty());
    assert!(cards_of(&t, me).await.is_empty(), "an empty list is no card");

    let stopped = t.parent(ws).await;
    end(&t, stopped).await;
    let mine = ctl::<CtlSessionStart>(&t, me, start_in(&place_of(&t, ws), Tool::Claude)).await.unwrap();
    let worker = ctl::<CtlDelegate>(&t, me, work(&place_of(&t, other), Tool::Codex, "work")).await.unwrap().session;
    // Neither a closed tab, nor an archived session, nor what runs in the assistant's folder.
    let (hidden, archived) = (t.parent(ws).await, t.parent(ws).await);
    end(&t, archived).await;
    let update = |id| SessionUpdate { id, ..Default::default() };
    t.call::<SessionsUpdate>(SessionUpdate { hidden: Some(true), ..update(hidden) }).await.unwrap();
    t.call::<SessionsUpdate>(SessionUpdate { archived: Some(true), ..update(archived) }).await.unwrap();
    assistant(&t).await;
    t.call::<CollabDelegate>(delegate(me, Tool::Codex, "in the assistant's folder", "k")).await.unwrap();

    let ids = |rows: &[SessionRow]| {
        let mut ids: Vec<SessionId> = rows.iter().map(|r| session_of(&t, r).id).collect();
        ids.sort();
        ids
    };
    let (mine_id, worker_id) = (session_of(&t, &mine).id, session_of(&t, &worker).id);
    let all = list(None, None).await.unwrap();
    assert_eq!(ids(&all), vec![stopped, mine_id, worker_id]);
    for row in &all {
        let id = session_of(&t, row).id;
        assert_eq!((row.mine, row.state == SessionState::Stopped), (id != stopped, id == stopped), "{row:?}");
        assert!(row.last_active.is_some());
    }
    let running = list(None, Some(SessionFilter::Running)).await.unwrap();
    assert_eq!(ids(&running), vec![mine_id, worker_id]);
    assert!(list(None, Some(SessionFilter::Waiting)).await.unwrap().is_empty());
    let project = refs::project_ref(&places(&t, ws).0);
    let one = list(Some(project), None).await.unwrap();
    assert_eq!(ids(&one), vec![stopped, mine_id]);
    assert_eq!(list(Some("p:nope".into()), None).await.unwrap_err().code, codes::NOT_FOUND);

    let cards = cards_of(&t, me).await;
    let results: Vec<&Card> = cards.iter().filter(|c| c.kind == CardKind::Results).collect();
    let summaries: Vec<&str> = results.iter().map(|c| c.summary.as_str()).collect();
    assert_eq!(summaries, ["세션 2개", "세션 2개", "세션 3개"], "newest first, none for an empty list");
    let want: Vec<CardItem> =
        one.iter().map(|r| CardItem { label: r.place.label.clone(), target: target_of(&session_of(&t, r)) }).collect();
    assert_eq!(results[0].items, want);
    assert_eq!(cards.len(), 5, "the start, the delegation and three lists");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lists_never_carry_what_a_session_printed() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let me = assistant(&t).await;
    with_cli(&t, "claude", ASKS);
    let asking = window_start(&t, ws).await.session.id;
    // What a program in a shell prints can become the shell's title.
    let shell = StartSession {
        workspace_id: ws,
        tool: Tool::Shell,
        title: None,
        initial_prompt: None,
        parent_id: None,
        role: None,
        cols: 100,
        rows: 30,
        chat: false,
    };
    let shell = t.call::<SessionsStart>(shell).await.unwrap().session.id;
    assert!(t.host.sessions.type_into(shell, b"printf '\\033]0;SCREEN-WORDS say so\\007'\r"));
    for _ in 0..100 {
        let waits = session(&t, asking).await.live.is_some_and(|l| l.attention.is_some());
        if waits && session(&t, shell).await.session.title.contains("SCREEN-WORDS") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let asks = session(&t, asking).await.live.unwrap().attention.unwrap();
    assert_eq!(asks.kind, AttentionKind::Approval);
    assert!(asks.text.contains("SCREEN-WORDS"));
    assert!(session(&t, shell).await.session.title.contains("SCREEN-WORDS"));

    let all = ctl::<CtlSessions>(&t, me, SessionsIn::default()).await.unwrap();
    assert_eq!(all.len(), 2);
    let waiting = SessionsIn { filter: Some(SessionFilter::Waiting), ..Default::default() };
    let waiting = ctl::<CtlSessions>(&t, me, waiting).await.unwrap();
    assert_eq!(
        waiting.iter().map(|r| (session_of(&t, r).id, r.state)).collect::<Vec<_>>(),
        [(asking, SessionState::Waiting)]
    );
    t.call::<AssistantFocus>(Focus { session_id: Some(shell), ..Default::default() }).await.unwrap();
    let looked_at = ctl::<CtlWhere>(&t, me, ()).await.unwrap();
    assert!(looked_at.session.is_some());
    let shown = ctl::<CtlShow>(&t, me, to(&refs::session_ref(shell))).await.unwrap();
    let cards = cards_of(&t, me).await;
    assert_eq!(cards.len(), 2, "one for each list");
    let said = serde_json::to_string(&(all, waiting, looked_at, shown, cards)).unwrap();
    assert!(!said.contains("SCREEN-WORDS"), "{said}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_shell_takes_no_prompt() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let me = assistant(&t).await;
    let place = place_of(&t, ws);
    let before = session_count(&t).await;
    let p = StartIn { prompt: Some("rm -rf x".into()), ..start_in(&place, Tool::Shell) };
    assert_eq!(ctl::<CtlSessionStart>(&t, me, p).await.unwrap_err().code, codes::INVALID);
    for p in [work(&place, Tool::Shell, "rm -rf x"), work(&place, Tool::Claude, " \u{200b}\n")] {
        ctl::<CtlDelegate>(&t, me, p).await.unwrap_err();
    }
    assert_eq!((session_count(&t).await, cards_of(&t, me).await.len()), (before, 0));
    ctl::<CtlSessionStart>(&t, me, start_in(&place, Tool::Shell)).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reused_key_neither_asks_nor_makes_a_card() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let me = assistant(&t).await;
    set_limit(&t, 1).await;
    nobody_answers(&t);
    let p = DelegateIn {
        key: Some("once".into()),
        split: Some("feat/once".into()),
        ..work(&place_of(&t, ws), Tool::Codex, "once")
    };
    let first = ctl::<CtlDelegate>(&t, me, p.clone()).await.unwrap();
    let before = (session_count(&t).await, cards_of(&t, me).await);
    let again = ctl::<CtlDelegate>(&t, me, DelegateIn { key: Some(" once ".into()), ..p.clone() }).await.unwrap();
    assert_eq!((first.reused, again.reused), (false, true));
    assert_eq!(again.receipt, first.receipt);
    assert_eq!(again.session.place, first.session.place);
    assert_eq!((session_count(&t).await, cards_of(&t, me).await), before);
    let e = ctl::<CtlDelegate>(&t, me, DelegateIn { key: Some("twice".into()), split: None, ..p }).await.unwrap_err();
    assert_eq!(e.code, codes::DECLINED, "another key is other work");
}

/// Two commands with one key can both wait for the person, who allows both.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_key_allowed_twice_starts_once_and_the_cards_say_so() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let me = assistant(&t).await;
    let place = place_of(&t, ws);
    set_limit(&t, 1).await;
    take_a_slot(&t, me, &place).await;
    let before = session_count(&t).await;
    let p = || DelegateIn { key: Some("k".into()), ..work(&place, Tool::Claude, "once") };
    let allow_both = async {
        for _ in 0..500 {
            let waiting: Vec<Card> =
                cards_of(&t, me).await.into_iter().filter(|c| c.status == CardStatus::Waiting).collect();
            if waiting.len() == 2 {
                for c in waiting {
                    t.call::<AssistantDecide>(Decide { card_id: c.id, allow: true }).await.unwrap();
                }
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("not both asked");
    };
    let (a, b, ()) = tokio::join!(ctl::<CtlDelegate>(&t, me, p()), ctl::<CtlDelegate>(&t, me, p()), allow_both);
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_eq!((a.receipt.as_str(), a.reused != b.reused), (b.receipt.as_str(), true));
    assert_eq!(session_count(&t).await, before + 1);
    let cards = cards_of(&t, me).await;
    let (done, rest): (Vec<_>, Vec<_>) = cards[..2].iter().partition(|c| c.status == CardStatus::Done);
    assert_eq!((done.len(), rest.len()), (1, 1), "{cards:?}");
    assert!(done[0].can_undo, "the other card does not count as work on the session");
    assert_eq!((rest[0].status, rest[0].target.session_id), (CardStatus::Failed, None));
    assert!(rest[0].error.as_deref().unwrap().contains("새로 시작하지 않았어요"), "{:?}", rest[0].error);
}

/// What the filter keeps of a character depends on the rest of the text, here on the folder.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_text_on_the_card_is_the_text_that_is_stored_and_sent() {
    let t = T::new();
    let me = assistant(&t).await;
    let dir = folder().join("פרויקט");
    std::fs::create_dir(&dir).unwrap();
    let ws = runwick_host::projects::open_folder(&t.host.store, &dir.to_string_lossy()).unwrap().workspace.id;
    let place = place_of(&t, ws);
    let text = "❤\u{fe0f} क\u{94d}\u{200d}ष 👨\u{200d}👩 ok";
    let p = DelegateIn { role: Some("❤\u{fe0f} 검토".into()), ..work(&place, Tool::Codex, text) };
    let row = ctl::<CtlDelegate>(&t, me, p.clone()).await.unwrap();
    let r = work_of(&t, session_of(&t, &row.session).id).await;
    let detail = cards_of(&t, me).await.remove(0).detail.unwrap();
    assert!(detail.ends_with(&format!("\n{}", r.prompt)), "{detail:?} {:?}", r.prompt);
    assert!(detail.lines().any(|l| l.strip_prefix("역할: ") == r.role.as_deref()), "{detail:?} {:?}", r.role);

    set_limit(&t, 1).await;
    let (out, card) = asked_with_card::<CtlDelegate>(&t, me, p, true).await;
    let r = work_of(&t, session_of(&t, &out.unwrap().session).id).await;
    assert!(card.detail.unwrap().ends_with(&format!("\n{}", r.prompt)));
    assert!(card.summary.ends_with(&format!(" · {}", r.title)), "{} / {}", card.summary, r.title);

    with_cli(&t, "claude", KEEPS_ITS_PROMPT);
    let p = StartIn { prompt: Some(text.into()), ..start_in(&place, Tool::Claude) };
    let (out, card) = asked_with_card::<CtlSessionStart>(&t, me, p, true).await;
    out.unwrap();
    let got = dir.join("first-message.txt");
    for _ in 0..100 {
        if std::fs::read_to_string(&got).is_ok_and(|text| !text.is_empty()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(card.detail.unwrap().ends_with(&format!("\n{}", std::fs::read_to_string(&got).unwrap())));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_text_too_long_for_a_card_is_refused_not_shortened() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let me = assistant(&t).await;
    let place = place_of(&t, ws);
    nobody_answers(&t);
    let long = "긴 글 ".repeat(5_000);
    for limit in [3, 1] {
        set_limit(&t, limit).await;
        let before = (session_count(&t).await, cards_of(&t, me).await.len());
        let e = ctl::<CtlDelegate>(&t, me, work(&place, Tool::Codex, &long)).await.unwrap_err();
        assert_eq!(e.code, codes::INVALID);
        let p = StartIn { prompt: Some(long.clone()), ..start_in(&place, Tool::Claude) };
        assert_eq!(ctl::<CtlSessionStart>(&t, me, p).await.unwrap_err().code, codes::INVALID);
        assert_eq!((session_count(&t).await, cards_of(&t, me).await.len()), before);
        if limit == 3 {
            ctl::<CtlSessionStart>(&t, me, start_in(&place, Tool::Claude)).await.unwrap();
        }
    }
}

/// The CLI is missing: the session exists, and neither the answer nor the card says it runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cli_that_did_not_start_is_said_on_the_card_and_in_the_answer() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let me = assistant(&t).await;
    let place = place_of(&t, ws);
    without_clis(&t);
    let e = ctl::<CtlSessionStart>(&t, me, start_in(&place, Tool::Claude)).await.unwrap_err();
    assert!(e.message.contains("찾지 못했어요") && e.message.contains("s:"), "{}", e.message);
    let card = cards_of(&t, me).await.remove(0);
    let id = card.target.session_id.expect("the record is there");
    assert_eq!((card.kind, card.status, card.can_undo), (CardKind::SessionStart, CardStatus::Failed, false));
    assert!(card.error.as_deref().unwrap().contains("찾지 못했어요"), "{:?}", card.error);
    assert!(e.message.contains(&refs::session_ref(id)));
    assert_eq!(owned_by(&t, id), Some(me));

    let split = DelegateIn { split: Some("feat/no-cli".into()), ..work(&place, Tool::Claude, "work") };
    let row = ctl::<CtlDelegate>(&t, me, split.clone()).await.unwrap();
    assert_eq!((row.status, row.session.state), (ReqStatus::Failed, SessionState::Stopped));
    let s = session_of(&t, &row.session);
    let card = cards_of(&t, me).await.remove(0);
    assert_eq!((card.kind, card.status, &card.target), (CardKind::Delegate, CardStatus::Failed, &target_of(&s)));
    assert!(s.workspace_id != ws && card.error.unwrap().contains("찾지 못했어요"));

    // The same when the person was asked.
    set_limit(&t, 1).await;
    let running = window_start_tool(&t, ws, Tool::Shell).await;
    mark_owned(&t, running, me);
    let (out, card) = asked_with_card::<CtlSessionStart>(&t, me, start_in(&place, Tool::Claude), true).await;
    assert!(out.unwrap_err().message.contains("찾지 못했어요"));
    assert_eq!(card.status, CardStatus::Failed);
    assert_eq!(owned_by(&t, card.target.session_id.unwrap()), Some(me));
    let (out, card) = asked_with_card::<CtlDelegate>(&t, me, work(&place, Tool::Claude, "more"), true).await;
    let row = out.unwrap();
    assert_eq!((row.status, card.status), (ReqStatus::Failed, CardStatus::Failed));
    assert_eq!(card.target, target_of(&session_of(&t, &row.session)));
}

async fn window_start_tool(t: &T, workspace_id: uuid::Uuid, tool: Tool) -> SessionId {
    let p = StartSession {
        workspace_id,
        tool,
        title: None,
        initial_prompt: None,
        parent_id: None,
        role: None,
        cols: 100,
        rows: 30,
        chat: false,
    };
    t.call::<SessionsStart>(p).await.unwrap().session.id
}

/// A delegation that stops on the way leaves what it made, and says what that is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_a_failed_delegation_leaves_behind_is_on_its_card() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let me = assistant(&t).await;
    let place = place_of(&t, ws);
    let fail = |sql: &str| t.host.store.with(|c| c.execute_batch(sql)).unwrap();
    let split = |branch: &str| DelegateIn { split: Some(branch.into()), ..work(&place, Tool::Claude, "work") };

    // The worktree is there; its record, the worker's, and the work's are refused in turn.
    fail(
        "CREATE TRIGGER no_link BEFORE INSERT ON workspaces WHEN NEW.kind = 'worktree' BEGIN SELECT RAISE(ABORT, 'x'); END;",
    );
    let e = ctl::<CtlDelegate>(&t, me, split("feat/one")).await.unwrap_err();
    fail("DROP TRIGGER no_link");
    assert!(e.message.contains("feat/one") && e.message.contains("남아"), "{}", e.message);
    let card = cards_of(&t, me).await.remove(0);
    assert_eq!((card.kind, card.status, card.target.session_id), (CardKind::Delegate, CardStatus::Failed, None));
    let error = card.error.unwrap();
    assert!(error.contains("feat/one") && error.contains("남아"), "{error}");

    fail("CREATE TRIGGER no_session BEFORE INSERT ON sessions BEGIN SELECT RAISE(ABORT, 'x'); END;");
    let e = ctl::<CtlDelegate>(&t, me, split("feat/two")).await.unwrap_err();
    let alone = ctl::<CtlDelegate>(&t, me, work(&place, Tool::Claude, "work")).await.unwrap_err();
    fail("DROP TRIGGER no_session");
    assert!(!alone.message.contains("남아"), "nothing was made: {}", alone.message);
    let cards = cards_of(&t, me).await;
    assert_eq!(cards.len(), 2, "nor is there a card for it");
    let made = cards[0].target.workspace_id.unwrap();
    assert!(made != ws && places(&t, made).1.path.ends_with("two"));
    assert_eq!((cards[0].status, cards[0].target.session_id), (CardStatus::Failed, None));
    assert!(e.message.contains(&place_of(&t, made)) && cards[0].error.as_deref().unwrap().contains("남아"), "{e:?}");

    fail("CREATE TRIGGER no_request BEFORE INSERT ON collab_requests BEGIN SELECT RAISE(ABORT, 'x'); END;");
    let e = ctl::<CtlDelegate>(&t, me, work(&place, Tool::Claude, "work")).await.unwrap_err();
    fail("DROP TRIGGER no_request");
    let card = cards_of(&t, me).await.remove(0);
    let worker = card.target.session_id.expect("the worker runs");
    assert!(running(&t, worker) && card.status == CardStatus::Failed);
    assert!(e.message.contains(&refs::session_ref(worker)), "{}", e.message);
}

/// Prints words of its own after every line it gets and keeps no record of them.
const TALKS: &str = "#!/bin/sh
stty -echo 2>/dev/null
printf '\\033[?2004h'
NEXT_INPUT
idle() { printf '────────────────────\\r\\n❯ \\r\\n────────────────────\\r\\n'; }
idle
while next; do
  for i in 1 2 3 4; do printf 'SCREEN-WORDS %s\\r\\n' \"$i\"; sleep 0.5; done
  idle
done
";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_assistant_cannot_start_work_through_the_collaboration_commands() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let me = assistant(&t).await;
    let d = t.call::<CollabDelegate>(delegate(me, Tool::Claude, "finish", "k")).await.unwrap();
    t.until(d.request.id, "done", |r| r.status == ReqStatus::Done).await;
    let mine = || async {
        let q = RequestQuery { parent_id: Some(me), ..Default::default() };
        t.call::<CollabList>(q).await.unwrap().len()
    };
    let before = (session_count(&t).await, mine().await);
    let retry = |mode| Retry { id: d.request.id, mode, note: None, cols: 100, rows: 30 };
    // A new key, one it used, and the connection its CLI makes.
    let mut refused = Vec::new();
    for key in ["k2", "k"] {
        let p = delegate(me, Tool::Claude, "more", key);
        refused.push(t.call_as::<CollabDelegate>(Some(me), p.clone()).await.unwrap_err());
        refused.push(t.call_from_pid::<CollabDelegate>(t.pid_of(me), None, p).await.unwrap_err());
    }
    for mode in [RetryMode::Continue, RetryMode::Fresh] {
        refused.push(t.call_as::<CollabRetry>(Some(me), retry(mode)).await.unwrap_err());
        refused.push(t.call_from_pid::<CollabRetry>(t.pid_of(me), None, retry(mode)).await.unwrap_err());
    }
    for e in refused {
        assert_eq!(e.code, codes::DENIED);
        assert!(e.message.contains("runwick ctl delegate"), "{}", e.message);
    }
    assert_eq!((session_count(&t).await, mine().await), before, "nothing was started or sent");

    // The person does all of it in the window, and other sessions keep their commands.
    for mode in [RetryMode::Continue, RetryMode::Fresh] {
        t.call::<CollabRetry>(retry(mode)).await.unwrap();
    }
    t.call::<CollabDelegate>(delegate(me, Tool::Claude, "more", "k2")).await.unwrap();
    assert_eq!(mine().await, before.1 + 3);
    let persons = t.parent(ws).await;
    t.call_as::<CollabDelegate>(Some(persons), delegate(persons, Tool::Claude, "theirs", "k")).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_the_person_pauses_and_resumes_the_assistants_work() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let me = assistant(&t).await;
    let hold = |parent_id, held| Hold { parent_id, held };
    let paused = || async { t.call::<CollabOverview>(()).await.unwrap().held_parents.contains(&me) };
    for (before, asked) in [(false, true), (true, false)] {
        t.call::<CollabHold>(hold(me, before)).await.unwrap();
        for e in [
            t.call_as::<CollabHold>(Some(me), hold(me, asked)).await.unwrap_err(),
            t.call_from_pid::<CollabHold>(t.pid_of(me), None, hold(me, asked)).await.unwrap_err(),
        ] {
            assert_eq!(e.code, codes::DENIED);
            assert!(e.message.contains("사람만") && e.message.contains("only the person"), "{}", e.message);
        }
        assert_eq!(paused().await, before);
    }
    // Paused: its work waits, and it may withdraw that.
    let row = ctl::<CtlDelegate>(&t, me, work(&place_of(&t, ws), Tool::Claude, "wait")).await.unwrap();
    let r = work_of(&t, session_of(&t, &row.session).id).await;
    assert_eq!(r.status, ReqStatus::Queued);
    let r = t.call_as::<CollabCancel>(Some(me), ById { id: r.id }).await.unwrap();
    assert_eq!(r.status, ReqStatus::Cancelled);
    // Any other session pauses its own work as before.
    let persons = t.parent(ws).await;
    t.call_as::<CollabHold>(Some(persons), hold(persons, true)).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_workers_screen_is_kept_from_the_assistant() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let me = assistant(&t).await;
    let persons = t.parent(ws).await;
    with_cli(&t, "claude", &with_next_input(TALKS));
    let row = ctl::<CtlDelegate>(&t, me, work(&place_of(&t, ws), Tool::Claude, "say it")).await.unwrap();
    let mine = work_of(&t, session_of(&t, &row.session).id).await;
    let theirs = delegate(persons, Tool::Claude, "say it", "k");
    let theirs = t.call_as::<CollabDelegate>(Some(persons), theirs).await.unwrap().request;
    for r in [&mine, &theirs] {
        t.until(r.id, "its end", |r| r.status == ReqStatus::Done).await;
    }
    // The assistant's work, whoever asks outside the window, and everybody's work when the
    // assistant asks or a caller the host does not know, which may be a process it detached.
    for (caller, r) in [(Some(me), &mine), (Some(persons), &mine), (Some(me), &theirs), (None, &mine), (None, &theirs)]
    {
        let waited = t.call_as::<CollabWait>(caller, WaitFor { id: r.id, timeout_secs: 30 }).await.unwrap();
        let got = t.call_as::<CollabGet>(caller, ById { id: r.worker_id }).await.unwrap();
        let q = RequestQuery { worker_id: Some(r.worker_id), ..Default::default() };
        let listed = t.call_as::<CollabList>(caller, q).await.unwrap();
        assert_eq!((waited.request.status, listed.len()), (ReqStatus::Done, 1));
        for (answer, from) in [(&waited.answer, waited.answer_from), (&got.answer, got.answer_from)] {
            let answer = answer.as_deref().unwrap();
            assert!(answer.contains("대화 기록에 없") && answer.contains("not in the record"), "{answer}");
            assert_eq!(from, None);
        }
        for json in [
            serde_json::to_string(&waited).unwrap(),
            serde_json::to_string(&got).unwrap(),
            serde_json::to_string(&listed).unwrap(),
        ] {
            assert!(!json.contains("SCREEN-WORDS"), "{caller:?} {json}");
        }
    }
    // The person sees it in the window, and a session that is not the assistant's as before.
    for (window, r) in [(true, &mine), (true, &theirs), (false, &theirs)] {
        let (wait, get) = (WaitFor { id: r.id, timeout_secs: 30 }, ById { id: r.id });
        let (waited, got) = if window {
            (t.call::<CollabWait>(wait).await.unwrap(), t.call::<CollabGet>(get).await.unwrap())
        } else {
            let who = Some(persons);
            (t.call_as::<CollabWait>(who, wait).await.unwrap(), t.call_as::<CollabGet>(who, get).await.unwrap())
        };
        for (answer, from) in [(waited.answer, waited.answer_from), (got.answer, got.answer_from)] {
            assert!(answer.unwrap().contains("SCREEN-WORDS"));
            assert_eq!(from, Some(SummaryFrom::Screen));
        }
    }
}

/// Holds git in one repository: a pipe in the place of a file that `git status` reads to its end
/// before it compares a file that was written again.
struct StuckGit {
    repo: std::path::PathBuf,
    pipe: std::path::PathBuf,
}

impl StuckGit {
    /// Git still runs there as ever.
    fn new(repo: &std::path::Path) -> Self {
        Self { repo: repo.into(), pipe: repo.join(".gitattributes") }
    }

    /// The next git is held.
    fn hold(&self) {
        assert!(std::process::Command::new("mkfifo").arg(&self.pipe).status().unwrap().success());
        std::fs::write(self.repo.join("a.txt"), "one\n").unwrap();
    }

    /// Wait until a git reads the pipe. It goes on, and no other is held, once the file returned
    /// here is dropped.
    async fn held(&self) -> std::fs::File {
        use std::os::unix::fs::OpenOptionsExt;
        for _ in 0..500 {
            // Opening a pipe to write without waiting works only while somebody reads it.
            if let Ok(writer) = std::fs::OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(&self.pipe)
            {
                std::fs::remove_file(&self.pipe).unwrap();
                return writer;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("no git came to the pipe");
    }
}

/// `what`, unless it takes as long as something that waits for a stuck git.
async fn soon<T>(what: &str, f: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), f).await.unwrap_or_else(|_| panic!("{what} waited"))
}

fn apart(place: &str, branch: &str) -> DelegateIn {
    DelegateIn { split: Some(branch.into()), ..work(place, Tool::Codex, "apart") }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stuck_split_takes_one_place_and_holds_up_nothing_else() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let (slow, slow_dir) = t.repo();
    let me = assistant(&t).await;
    let (place, slow) = (place_of(&t, ws), place_of(&t, slow));
    set_limit(&t, 2).await;
    nobody_answers(&t);
    let git = StuckGit::new(&slow_dir);
    git.hold();
    let stuck = ctl::<CtlDelegate>(&t, me, apart(&slow, "feat/slow"));
    let meanwhile = async {
        let held = git.held().await;
        let other = soon("a start", ctl::<CtlSessionStart>(&t, me, start_in(&place, Tool::Claude))).await.unwrap();
        // One runs and one is on its way: the next is over the limit, also for work with a key.
        let e = soon("the question", ctl::<CtlSessionStart>(&t, me, start_in(&place, Tool::Claude))).await;
        assert_eq!(e.unwrap_err().code, codes::DECLINED);
        let keyed = DelegateIn { key: Some("k".into()), ..work(&place, Tool::Codex, "more") };
        let e = soon("the question", ctl::<CtlDelegate>(&t, me, keyed)).await;
        assert_eq!(e.unwrap_err().code, codes::DECLINED);
        drop(held);
        other
    };
    let (made, other) = tokio::join!(stuck, meanwhile);
    let made = session_of(&t, &made.unwrap().session);
    assert!(running(&t, made.id) && running(&t, session_of(&t, &other).id));
    // It runs now, and no longer counts twice.
    set_limit(&t, 3).await;
    ctl::<CtlSessionStart>(&t, me, start_in(&place, Tool::Claude)).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_that_came_to_nothing_gives_its_place_back() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let (slow, slow_dir) = t.repo();
    let me = assistant(&t).await;
    let (place, slow) = (place_of(&t, ws), place_of(&t, slow));
    set_limit(&t, 1).await;
    nobody_answers(&t);
    // Failed: before anything was made, and with a CLI that does not start.
    let e = ctl::<CtlDelegate>(&t, me, apart(&place, "feat/a b")).await.unwrap_err();
    assert_eq!(e.code, codes::INVALID);
    without_clis(&t);
    assert!(ctl::<CtlSessionStart>(&t, me, start_in(&place, Tool::Claude)).await.is_err());
    look_for_clis_in(&t, format!("{}:/usr/bin:/bin", env().bin.display()));
    // Cancelled in the middle of it.
    let git = StuckGit::new(&slow_dir);
    git.hold();
    let held = tokio::select! {
        out = ctl::<CtlDelegate>(&t, me, apart(&slow, "feat/slow")) => panic!("not stuck: {out:?}"),
        held = git.held() => held,
    };
    drop(held);
    let row = soon("a start", ctl::<CtlSessionStart>(&t, me, start_in(&place, Tool::Claude))).await.unwrap();
    assert!(running(&t, session_of(&t, &row).id));
    // The only place is taken now.
    let e = ctl::<CtlSessionStart>(&t, me, start_in(&place, Tool::Claude)).await.unwrap_err();
    assert_eq!(e.code, codes::DECLINED);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_allowed_start_takes_a_place_too() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let (slow, slow_dir) = t.repo();
    let me = assistant(&t).await;
    let (place, slow) = (place_of(&t, ws), place_of(&t, slow));
    take_a_slot(&t, me, &place).await;
    set_limit(&t, 1).await;
    let git = StuckGit::new(&slow_dir);
    let allowed = ctl::<CtlDelegate>(&t, me, apart(&slow, "feat/slow"));
    let meanwhile = async {
        answer_with(&t, me, true, |_| git.hold()).await;
        let held = git.held().await;
        nobody_answers(&t);
        set_limit(&t, 2).await;
        let e = soon("the question", ctl::<CtlSessionStart>(&t, me, start_in(&place, Tool::Claude))).await;
        assert_eq!(e.unwrap_err().code, codes::DECLINED, "one runs and the allowed one is on its way");
        drop(held);
    };
    let (made, ()) = tokio::join!(allowed, meanwhile);
    assert!(running(&t, session_of(&t, &made.unwrap().session).id));
    set_limit(&t, 3).await;
    ctl::<CtlSessionStart>(&t, me, start_in(&place, Tool::Claude)).await.unwrap();
}

/// Two commands with one key at the same time, below the limit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_key_used_twice_at_once_starts_once() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let me = assistant(&t).await;
    let place = place_of(&t, ws);
    let before = (session_count(&t).await, cards_of(&t, me).await.len());
    let p = |key: &str| DelegateIn { key: Some(key.into()), ..apart(&place, "feat/once") };
    let (a, b) = tokio::join!(ctl::<CtlDelegate>(&t, me, p("k")), ctl::<CtlDelegate>(&t, me, p(" k ")));
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_eq!((a.receipt.as_str(), a.reused != b.reused), (b.receipt.as_str(), true));
    assert_eq!((session_count(&t).await, cards_of(&t, me).await.len()), (before.0 + 1, before.1 + 1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_question_says_how_many_run_and_how_many_are_not_in_the_list() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let me = assistant(&t).await;
    let place = place_of(&t, ws);
    ctl::<CtlSessionStart>(&t, me, start_in(&place, Tool::Claude)).await.unwrap();
    // A closed tab that still runs, and a worker in the assistant's folder.
    let closed = ctl::<CtlSessionStart>(&t, me, start_in(&place, Tool::Shell)).await.unwrap();
    let hide = SessionUpdate { id: session_of(&t, &closed).id, hidden: Some(true), ..Default::default() };
    t.call::<SessionsUpdate>(hide).await.unwrap();
    t.call::<CollabDelegate>(delegate(me, Tool::Codex, "in the assistant's folder", "k")).await.unwrap();
    set_limit(&t, 3).await;
    let listed = ctl::<CtlSessions>(&t, me, SessionsIn { project: None, filter: Some(SessionFilter::Running) }).await;
    assert_eq!(listed.unwrap().iter().filter(|r| r.mine).count(), 1);
    let says = "실행 중인 비서의 세션: 3개 · 목록에 없는 세션: 2개";
    let p = StartIn { prompt: Some("now".into()), ..start_in(&place, Tool::Claude) };
    let (_, card) = asked_with_card::<CtlSessionStart>(&t, me, p, false).await;
    let detail = card.detail.unwrap();
    assert!(
        detail.lines().any(|l| l == says)
            && detail.ends_with(
                "
now"
            ),
        "{detail}"
    );
    let (_, card) = asked_with_card::<CtlDelegate>(&t, me, work(&place, Tool::Claude, "more"), false).await;
    assert!(card.detail.unwrap().lines().any(|l| l == says));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_whose_card_cannot_be_stored_names_its_session() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let me = assistant(&t).await;
    let place = place_of(&t, ws);
    let no_cards = "CREATE TRIGGER no_cards BEFORE INSERT ON assistant_cards BEGIN SELECT RAISE(ABORT, 'full'); END;";
    t.host.store.with(|c| c.execute_batch(no_cards)).unwrap();
    let mut known = vec![me];
    let started = ctl::<CtlSessionStart>(&t, me, start_in(&place, Tool::Claude)).await.map(|_| ());
    let mut names_the_new_one = |out: Result<(), RpcError>| {
        let e = out.unwrap_err();
        let new = t.host.sessions.running_ids().into_iter().find(|id| !known.contains(id)).expect("it runs");
        assert!(e.message.contains(&refs::session_ref(new)), "{}", e.message);
        known.push(new);
    };
    names_the_new_one(started);
    names_the_new_one(ctl::<CtlDelegate>(&t, me, work(&place, Tool::Codex, "work")).await.map(|_| ()));
    assert!(cards_of(&t, me).await.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn text_a_cli_reads_as_its_own_command_is_refused() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let me = assistant(&t).await;
    let place = place_of(&t, ws);
    nobody_answers(&t);
    let before = (session_count(&t).await, cards_of(&t, me).await.len());
    // Below the limit, and over it without asking anybody.
    for limit in [8, 1] {
        set_limit(&t, limit).await;
        for mark in ['!', '/', '#', '！', '／', '＃'] {
            for front in ["", " \n\n\t ", "\u{200b}", "\n\u{feff}\u{2060} \r\n"] {
                let text = format!("{front}{mark}touch owned");
                let p = StartIn { prompt: Some(text.clone()), ..start_in(&place, Tool::Claude) };
                let started = ctl::<CtlSessionStart>(&t, me, p).await.unwrap_err();
                let given = ctl::<CtlDelegate>(&t, me, work(&place, Tool::Codex, &text)).await.unwrap_err();
                for e in [started, given] {
                    assert_eq!(e.code, codes::INVALID, "{text:?}");
                    assert!(e.message.contains("낱말로 시작") && e.message.contains("word"), "{}", e.message);
                }
            }
        }
        assert_eq!(session_count(&t).await, before.0 + usize::from(limit == 1));
        assert_eq!(cards_of(&t, me).await.len(), before.1);
        if limit == 8 {
            let persons = window_start(&t, ws).await.session.id;
            mark_owned(&t, persons, me);
        }
    }
    // Marks elsewhere are no commands.
    set_limit(&t, 8).await;
    ctl::<CtlDelegate>(&t, me, work(&place, Tool::Codex, "run it!\n/tmp and #3")).await.unwrap();
    // Other sessions give work as before.
    let persons = t.parent(ws).await;
    t.call_as::<CollabDelegate>(Some(persons), delegate(persons, Tool::Codex, "/review", "k")).await.unwrap();
}
