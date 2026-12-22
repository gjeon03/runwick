//! What the tests of the assistant share: a running conversation, its `ctl` calls, its cards and
//! the person who answers them, and the sessions and CLIs around it.

use super::*;
use runwick_core::api::assistant::*;
use runwick_core::api::collab::{CollabList, RequestQuery};
use runwick_core::api::ctl::*;
use runwick_core::api::projects::{Project, Workspace};
use runwick_core::api::sessions::*;
use runwick_host::assistant::refs;

/// A running assistant conversation.
pub async fn assistant(t: &T) -> SessionId {
    t.call::<AssistantStart>(StartAssistant {
        tool: Tool::Claude,
        inherit_from: None,
        chat: false,
        cols: 100,
        rows: 30,
    })
    .await
    .unwrap()
    .session
    .id
}

/// A `ctl` call from the process of `session`'s run, as `runwick ctl` inside it makes.
pub async fn ctl<M: Method>(t: &T, session: SessionId, p: M::Params) -> Result<M::Output, RpcError> {
    t.call_from_pid::<M>(t.pid_of(session), None, p).await
}

pub fn mark_owned(t: &T, worker: SessionId, assistant: SessionId) {
    t.host
        .store
        .with(|c| {
            c.execute("INSERT INTO assistant_owned (session_id, assistant_id) VALUES (?1, ?2)", [worker, assistant])
        })
        .unwrap();
}

/// A session the window starts in a workspace.
pub async fn window_start(t: &T, workspace_id: uuid::Uuid) -> SessionInfo {
    let p = StartSession {
        workspace_id,
        tool: Tool::Claude,
        title: None,
        initial_prompt: None,
        parent_id: None,
        role: None,
        cols: 100,
        rows: 30,
        chat: false,
    };
    t.call::<SessionsStart>(p).await.unwrap()
}

/// Stop a session's run and wait until it is over.
pub async fn end(t: &T, id: SessionId) {
    t.call::<SessionsStop>(Stop { id, force: true }).await.unwrap();
    for _ in 0..50 {
        if !t.host.sessions.running_ids().contains(&id) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the run did not end");
}

pub fn places(t: &T, ws: uuid::Uuid) -> (Project, Workspace) {
    let w = runwick_host::projects::get_workspace(&t.host.store, ws).unwrap();
    (runwick_host::projects::get_project(&t.host.store, w.project_id).unwrap(), w)
}

pub fn place_of(t: &T, ws: uuid::Uuid) -> String {
    let (p, w) = places(t, ws);
    refs::workspace_place(&t.host.store, &p, &w).reference
}

pub fn start_in(place: &str, tool: Tool) -> StartIn {
    StartIn { place: place.into(), tool, title: None, prompt: None }
}

pub fn work(place: &str, tool: Tool, task: &str) -> DelegateIn {
    DelegateIn { place: place.into(), tool, split: None, role: None, title: None, task: task.into(), key: None }
}

pub fn session_of(t: &T, row: &SessionRow) -> Session {
    refs::find_session(&t.host.store, &row.place.reference).unwrap()
}

pub fn target_of(s: &Session) -> CardTarget {
    CardTarget {
        project_id: Some(s.project_id),
        workspace_id: Some(s.workspace_id),
        session_id: Some(s.id),
        note_id: None,
    }
}

/// The work a session was given first.
pub async fn work_of(t: &T, worker: SessionId) -> Request {
    let q = RequestQuery { worker_id: Some(worker), ..Default::default() };
    t.call::<CollabList>(q).await.unwrap().pop().unwrap()
}

pub async fn card(t: &T, me: SessionId, id: uuid::Uuid) -> Card {
    t.call::<AssistantCards>(ById { id: me }).await.unwrap().into_iter().find(|c| c.id == id).unwrap()
}

/// The cards of a conversation, newest first.
pub async fn cards_of(t: &T, me: SessionId) -> Vec<Card> {
    t.call::<AssistantCards>(ById { id: me }).await.unwrap()
}

/// Answer the next waiting card as the person; `before` runs first, while it still waits.
pub async fn answer_with(t: &T, me: SessionId, allow: bool, before: impl FnOnce(&Card)) -> Card {
    for _ in 0..200 {
        if let Some(card) = cards_of(t, me).await.into_iter().find(|c| c.status == CardStatus::Waiting) {
            before(&card);
            return t.call::<AssistantDecide>(Decide { card_id: card.id, allow }).await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no card waited");
}

/// A command that waits for the person, answered as soon as its card shows.
pub async fn asked<M: Method>(t: &T, me: SessionId, p: M::Params, allow: bool) -> Result<M::Output, RpcError> {
    tokio::join!(ctl::<M>(t, me, p), answer_with(t, me, allow, |_| {})).0
}

/// A command the person answers, and the card they answered.
pub async fn asked_with_card<M: Method>(
    t: &T,
    me: SessionId,
    p: M::Params,
    allow: bool,
) -> (Result<M::Output, RpcError>, Card) {
    let (out, answered) = tokio::join!(ctl::<M>(t, me, p), answer_with(t, me, allow, |_| {}));
    (out, card(t, me, answered.id).await)
}

/// Nobody is asked: the command would end declined at once.
pub fn nobody_answers(t: &T) {
    t.host.assistant.cards.set_wait(Duration::ZERO);
}

pub fn folder() -> std::path::PathBuf {
    std::fs::canonicalize(super::scratch::dir()).unwrap()
}

/// Runs started from now on find their CLIs in `path`.
pub fn look_for_clis_in(t: &T, path: String) {
    t.host.sessions.set_env_hook(std::sync::Arc::new(move |_| runwick_host::sessions::env::EnvOverlay {
        version: 1,
        set: vec![("PATH".into(), path.clone())],
        unset: vec![],
    }));
}

/// Runs started from now on get this CLI instead of the fake one of that name.
pub fn with_cli(t: &T, name: &str, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    let dir = folder();
    std::fs::write(dir.join(name), body).unwrap();
    std::fs::set_permissions(dir.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
    look_for_clis_in(t, format!("{}:{}:/usr/bin:/bin", dir.display(), env().bin.display()));
}
