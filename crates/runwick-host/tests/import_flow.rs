//! Taking over a conversation from an ordinary terminal (`docs/session-import.md`), end to end
//! with fake CLIs: the transcript and the running-CLI file are written the way the real ones do.

mod common;

use common::{T, env, git};
use runwick_core::api::import::*;
use runwick_core::api::projects::{ById, ProjectsList};
use runwick_core::api::sessions::*;
use runwick_core::rpc::codes;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;
use uuid::Uuid;

/// A CLI running in a terminal outside Runwick.
struct Terminal(Child);

impl Terminal {
    fn claude(conversation: &str, cwd: &Path) -> Terminal {
        let t = Terminal::silent(cwd);
        let dir = env().claude.join("sessions");
        std::fs::create_dir_all(&dir).unwrap();
        let now = runwick_core::now().timestamp_millis();
        let v = serde_json::json!({"pid": t.pid(), "sessionId": conversation, "cwd": cwd, "startedAt": now});
        std::fs::write(dir.join(format!("{}.json", t.pid())), v.to_string()).unwrap();
        t
    }

    /// A Claude Code that does not say which conversation it has (another version, for example).
    fn silent(cwd: &Path) -> Terminal {
        let mut cmd = Command::new("/bin/sleep");
        cmd.arg0("claude").arg("120").current_dir(cwd).stdin(Stdio::null());
        let t = Terminal(cmd.spawn().unwrap());
        std::thread::sleep(Duration::from_millis(300));
        t
    }

    fn pid(&self) -> u32 {
        self.0.id()
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A saved Claude Code conversation started in `cwd`.
fn talk(cwd: &Path, words: &str) -> String {
    let id = Uuid::new_v4().to_string();
    let name: String = cwd.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let dir = env().claude.join("projects").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let v = serde_json::json!({
        "type": "user", "uuid": Uuid::new_v4(), "timestamp": runwick_core::now(), "cwd": cwd, "entrypoint": "cli",
        "message": {"role": "user", "content": words},
    });
    std::fs::write(dir.join(format!("{id}.jsonl")), format!("{v}\n")).unwrap();
    id
}

fn wants(ws: Uuid, conversation: &str) -> ImportStart {
    ImportStart { workspace_id: ws, tool: Tool::Claude, conversation: conversation.into(), chat: false }
}

async fn sessions(t: &T) -> Vec<SessionInfo> {
    t.call::<SessionsList>(SessionQuery { include_hidden: true, ..Default::default() }).await.unwrap()
}

async fn opened(t: &T, id: Uuid) -> SessionId {
    for _ in 0..100 {
        let all = t.call::<ImportPending>(()).await.unwrap();
        match &all.iter().find(|i| i.id == id).expect("still kept").step {
            Step::Opened { session } => return *session,
            Step::Waiting | Step::Opening => tokio::time::sleep(Duration::from_millis(100)).await,
            other => panic!("{other:?}"),
        }
    }
    panic!("never opened")
}

fn arguments(session: &SessionInfo) -> String {
    let pid = session.live.as_ref().and_then(|l| l.pid).expect("running");
    let out = Command::new("/bin/ps").args(["-ww", "-o", "args=", "-p", &pid.to_string()]).output().unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_finished_conversation_continues_under_its_own_id_and_folder() {
    let t = T::new();
    let (ws, dir) = t.repo();
    let sub = dir.join("web");
    std::fs::create_dir_all(&sub).unwrap();
    let id = talk(&sub, "버튼을 고쳐줘");

    let found = t.call::<ImportFind>(InWorkspace { workspace_id: ws }).await.unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!((found[0].title.as_str(), found[0].running, found[0].session), ("버튼을 고쳐줘", Running::No, None));

    let done = t.call::<ImportOpen>(wants(ws, &id)).await.unwrap();
    let Step::Opened { session } = done.step else { panic!("{done:?}") };
    assert!(t.call::<ImportPending>(()).await.unwrap().is_empty());
    let all = sessions(&t).await;
    let s = all.iter().find(|s| s.session.id == session).unwrap();
    assert_eq!(s.session.provider_conv_id.as_deref(), Some(id.as_str()));
    assert_eq!(Path::new(&s.session.cwd), sub);
    assert_eq!((s.session.title.as_str(), s.session.title_user_set), ("버튼을 고쳐줘", false));
    assert!(arguments(s).contains(&format!("--resume {id}")), "{}", arguments(s));

    // Again: the same session, also when it was archived meanwhile.
    t.call::<SessionsStop>(Stop { id: session, force: true }).await.unwrap();
    t.call::<SessionsUpdate>(SessionUpdate { id: session, archived: Some(true), ..Default::default() }).await.unwrap();
    let found = t.call::<ImportFind>(InWorkspace { workspace_id: ws }).await.unwrap();
    assert_eq!(found[0].session, Some(session));
    assert_eq!(t.call::<ImportOpen>(wants(ws, &id)).await.unwrap().step, Step::Opened { session });
    let all = sessions(&t).await;
    assert_eq!(all.len(), 1);
    assert!(!all[0].session.archived);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_conversation_open_in_a_terminal_waits_for_its_end() {
    let t = T::new();
    let (ws, dir) = t.repo();
    let id = talk(&dir, "로그인");
    let terminal = Terminal::claude(&id, &dir);
    let found = t.call::<ImportFind>(InWorkspace { workspace_id: ws }).await.unwrap();
    assert_eq!(found[0].running, Running::Yes);
    let waiting = t.call::<ImportOpen>(wants(ws, &id)).await.unwrap();
    assert_eq!(waiting.step, Step::Waiting);
    tokio::time::sleep(Duration::from_millis(1700)).await;
    assert!(sessions(&t).await.is_empty(), "never at the same time as the terminal");
    drop(terminal);
    let session = opened(&t, waiting.id).await;
    assert_eq!(sessions(&t).await[0].session.id, session);
    // One window shows it, the others do not.
    assert!(t.call::<ImportDismiss>(ById { id: waiting.id }).await.unwrap());
    assert!(!t.call::<ImportDismiss>(ById { id: waiting.id }).await.unwrap());
}

#[tokio::test(flavor = "multi_thread")]
async fn waiting_can_be_called_off() {
    let t = T::new();
    let (ws, dir) = t.repo();
    let id = talk(&dir, "로그인");
    let terminal = Terminal::claude(&id, &dir);
    let waiting = t.call::<ImportOpen>(wants(ws, &id)).await.unwrap();
    assert!(t.call::<ImportDismiss>(ById { id: waiting.id }).await.unwrap());
    drop(terminal);
    tokio::time::sleep(Duration::from_millis(1700)).await;
    assert!(sessions(&t).await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_person_can_say_that_a_silent_cli_ended() {
    let t = T::new();
    let (ws, dir) = t.repo();
    let id = talk(&dir, "로그인");
    let _terminal = Terminal::silent(&dir);
    let unsure = t.call::<ImportOpen>(wants(ws, &id)).await.unwrap();
    assert_eq!(unsure.step, Step::Unsure);
    assert!(sessions(&t).await.is_empty());
    let accept = |ended| Accept { id: unsure.id, chat: false, ended };
    assert_eq!(t.call::<ImportAccept>(accept(false)).await.unwrap().step, Step::Unsure);
    // Saying so does not outweigh a terminal that has it open again.
    let again = Terminal::claude(&id, &dir);
    assert_eq!(t.call::<ImportAccept>(accept(true)).await.unwrap().step, Step::Waiting);
    drop(again);
    assert!(matches!(t.call::<ImportAccept>(accept(true)).await.unwrap().step, Step::Opened { .. }));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_import_leaves_nothing_behind() {
    let t = T::new();
    let (ws, dir) = t.repo();
    let none = t.call::<ImportOpen>(wants(ws, &Uuid::new_v4().to_string())).await.unwrap_err();
    assert_eq!(none.code, codes::NOT_FOUND);
    let id = talk(&dir, "로그인");
    // No CLI on the PATH of the run.
    t.host.sessions.set_env_hook(std::sync::Arc::new(|_| runwick_host::sessions::env::EnvOverlay {
        version: 0,
        set: vec![("PATH".into(), "/nowhere".into())],
        unset: vec![],
    }));
    assert!(t.call::<ImportOpen>(wants(ws, &id)).await.is_err());
    assert!(sessions(&t).await.is_empty());
    assert!(t.call::<ImportPending>(()).await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_terminal_can_only_ask() {
    let t = T::new();
    let (ws, dir) = t.repo();
    let id = talk(&dir, "로그인");
    let terminal = Terminal::claude(&id, &dir);
    let from = |pid| t.call_from_pid::<ImportAsk>(pid, None, ());
    assert!(from(std::process::id()).await.is_err(), "not in a CLI");
    for refused in [
        t.call_from_pid::<ImportOpen>(terminal.pid(), None, wants(ws, &id)).await.unwrap_err(),
        t.call_from_pid::<ImportPending>(terminal.pid(), None, ()).await.unwrap_err(),
        t.call_from_pid::<ImportSetSkill>(terminal.pid(), None, SetSkill { on: true }).await.unwrap_err(),
        t.call_as::<ImportAsk>(None, ()).await.unwrap_err(),
    ] {
        assert_eq!(refused.code, codes::DENIED);
    }

    assert_eq!(terminal_asks(&t, &terminal).await.title, "로그인");
    terminal_asks(&t, &terminal).await;
    let cards = t.call::<ImportPending>(()).await.unwrap();
    assert_eq!(cards.len(), 1, "one card for one conversation");
    assert_eq!((&cards[0].step, cards[0].workspace_id), (&Step::Asking, Some(ws)));
    assert!(sessions(&t).await.is_empty());

    let accept = Accept { id: cards[0].id, chat: false, ended: false };
    assert_eq!(t.call::<ImportAccept>(accept).await.unwrap().step, Step::Waiting);
    drop(terminal);
    let session = opened(&t, cards[0].id).await;

    // Later the person goes on with it in a terminal and wants it back.
    t.call::<SessionsStop>(Stop { id: session, force: true }).await.unwrap();
    t.call::<ImportDismiss>(ById { id: cards[0].id }).await.unwrap();
    let terminal = Terminal::claude(&id, &dir);
    terminal_asks(&t, &terminal).await;
    let card = t.call::<ImportPending>(()).await.unwrap().remove(0);
    let accept = Accept { id: card.id, chat: false, ended: false };
    assert_eq!(t.call::<ImportAccept>(accept).await.unwrap().step, Step::Waiting);
    drop(terminal);
    assert_eq!(opened(&t, card.id).await, session);
    let all = sessions(&t).await;
    assert_eq!(all.len(), 1);
    assert!(arguments(&all[0]).contains(&format!("--resume {id}")));
}

async fn terminal_asks(t: &T, terminal: &Terminal) -> Asked {
    // The command runs below the CLI; the host walks up from it.
    t.call_from_pid::<ImportAsk>(terminal.pid(), None, ()).await.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn accepting_from_an_unknown_folder_adds_it_as_a_project() {
    let t = T::new();
    let dir: PathBuf = std::fs::canonicalize(common::scratch::dir()).unwrap();
    git(&dir, &["init", "-q"]);
    let sub = dir.join("app");
    std::fs::create_dir_all(&sub).unwrap();
    let id = talk(&sub, "처음 보는 폴더");
    let terminal = Terminal::claude(&id, &sub);
    let asked = terminal_asks(&t, &terminal).await;
    assert_eq!(Path::new(&asked.folder), dir, "the repository, not the folder inside it");
    assert!(t.call::<ProjectsList>(()).await.unwrap().is_empty(), "asking adds nothing");
    let card = t.call::<ImportPending>(()).await.unwrap().remove(0);
    drop(terminal);
    let done = t.call::<ImportAccept>(Accept { id: card.id, chat: false, ended: false }).await.unwrap();
    assert!(matches!(done.step, Step::Opened { .. }), "{done:?}");
    assert_eq!(t.call::<ProjectsList>(()).await.unwrap().len(), 1);
    assert_eq!(Path::new(&sessions(&t).await[0].session.cwd), sub);
}

/// Every CLI started from now on is this script.
fn cli(t: &T, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    let bin = common::scratch::dir();
    let file = bin.join("claude");
    std::fs::write(&file, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:/usr/bin:/bin", bin.display());
    t.host.sessions.set_env_hook(std::sync::Arc::new(move |_| runwick_host::sessions::env::EnvOverlay {
        version: 0,
        set: vec![("PATH".into(), path.clone())],
        unset: vec![],
    }));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cli_that_refuses_the_conversation_leaves_no_session() {
    let t = T::new();
    let (ws, dir) = t.repo();
    let id = talk(&dir, "로그인");
    for (body, chat, reason) in [
        ("echo 'No conversation found with session ID: x'; exec sleep 60", false, "No conversation found"),
        ("echo 'broken settings'; exit 1", false, "broken settings"),
        ("echo 'No conversation found with session ID: x' >&2; exit 1", true, "No conversation found"),
        ("echo 'broken settings' >&2; exit 1", true, "broken settings"),
    ] {
        cli(&t, body);
        let refused = t.call::<ImportOpen>(ImportStart { chat, ..wants(ws, &id) }).await.unwrap_err();
        assert!(refused.message.contains(reason), "{}", refused.message);
        assert!(sessions(&t).await.is_empty(), "{body} chat {chat}");
    }
    assert!(t.call::<ImportPending>(()).await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn declining_while_it_opens_takes_it_back() {
    let t = std::sync::Arc::new(T::new());
    let (ws, dir) = t.repo();
    let id = talk(&dir, "로그인");
    cli(&t, "echo $$ > started; exec sleep 60");
    let opening = tokio::spawn({
        let (t, p) = (t.clone(), wants(ws, &id));
        async move { t.call::<ImportOpen>(p).await }
    });
    let started = dir.join("started");
    for _ in 0..100 {
        if started.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let row = t.call::<ImportPending>(()).await.unwrap().remove(0);
    assert_eq!(row.step, Step::Opening);
    assert!(t.call::<ImportDismiss>(ById { id: row.id }).await.unwrap());
    assert_eq!(opening.await.unwrap().unwrap_err().code, codes::NOT_FOUND);
    assert!(sessions(&t).await.is_empty());
    let pid = std::fs::read_to_string(started).unwrap();
    let alive = Command::new("/bin/kill").args(["-0", pid.trim()]).stderr(Stdio::null()).status().unwrap();
    assert!(!alive.success(), "its CLI ended too");
}

#[tokio::test(flavor = "multi_thread")]
async fn asking_again_after_a_failure_asks_again() {
    let t = T::new();
    let (_, dir) = t.repo();
    let id = talk(&dir, "로그인");
    let terminal = Terminal::claude(&id, &dir);
    terminal_asks(&t, &terminal).await;
    let card = t.call::<ImportPending>(()).await.unwrap().remove(0);
    cli(&t, "exit 1");
    let accept = Accept { id: card.id, chat: false, ended: false };
    assert_eq!(t.call::<ImportAccept>(accept).await.unwrap().step, Step::Waiting);
    drop(terminal);
    let step = || async { t.call::<ImportPending>(()).await.unwrap().remove(0).step };
    for _ in 0..100 {
        if !matches!(step().await, Step::Waiting | Step::Opening) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(matches!(step().await, Step::Failed { .. }));
    let terminal = Terminal::claude(&id, &dir);
    terminal_asks(&t, &terminal).await;
    assert_eq!(step().await, Step::Asking);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_conversation_that_runs_in_runwick_leads_to_its_session() {
    let t = T::new();
    let (ws, dir) = t.repo();
    let p = StartSession {
        workspace_id: ws,
        tool: Tool::Claude,
        title: None,
        initial_prompt: None,
        parent_id: None,
        role: None,
        cols: 100,
        rows: 30,
        chat: false,
    };
    let session = t.call::<SessionsStart>(p).await.unwrap().session.id;
    // `/clear` in it began a conversation Runwick has no record of.
    let id = talk(&dir, "새 이야기");
    let sessions_dir = env().claude.join("sessions");
    std::fs::create_dir_all(&sessions_dir).unwrap();
    let pid = t.pid_of(session);
    let v = serde_json::json!({"pid": pid, "sessionId": id, "startedAt": runwick_core::now().timestamp_millis()});
    std::fs::write(sessions_dir.join(format!("{pid}.json")), v.to_string()).unwrap();
    let found = t.call::<ImportFind>(InWorkspace { workspace_id: ws }).await.unwrap();
    assert_eq!(found[0].session, Some(session));
    assert_eq!(t.call::<ImportOpen>(wants(ws, &id)).await.unwrap().step, Step::Opened { session });
}

#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread")]
async fn a_korean_folder_is_found_however_the_disk_spells_it() {
    let t = T::new();
    let base = std::fs::canonicalize(common::scratch::dir()).unwrap();
    let apart = base.join("\u{1112}\u{1161}\u{11ab}");
    std::fs::create_dir_all(&apart).unwrap();
    let opened = runwick_host::projects::open_folder(&t.host.store, &apart.to_string_lossy()).unwrap();
    // Claude Code writes the folder in composed letters.
    talk(&base.join("한"), "한글 폴더");
    let found = t.call::<ImportFind>(InWorkspace { workspace_id: opened.workspace.id }).await.unwrap();
    assert_eq!(found.iter().map(|f| f.title.as_str()).collect::<Vec<_>>(), ["한글 폴더"]);
}
