//! Archive contracts exercised through the router without a socket or personal data.

use super::*;
use crate::store::Store;
use runwick_core::api::host::HostInfo;
use runwick_core::api::records::{Anchor, ContextQuery, RecordsContext, RecordsSearch, SearchQuery};
use runwick_core::rpc::Method;
use std::sync::atomic::Ordering;

pub(super) fn fixture() -> (Ctx, Router, SessionId, Arc<Rt>) {
    let store = Store::open_in_memory().unwrap();
    let (project, workspace, session, message) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    store.with(|c| {
        c.execute("INSERT INTO projects (id, name, root, created_at) VALUES (?1, 'archive test', '/test', '2026-01-01T00:00:00Z')", [project])?;
        c.execute("INSERT INTO workspaces (id, project_id, name, path, kind, created_at) VALUES (?1, ?2, 'default', '/test', 'default', '2026-01-01T00:00:00Z')", rusqlite::params![workspace, project])?;
        c.execute("INSERT INTO sessions (id, project_id, workspace_id, title, tool, cwd, created_at, ended_at, hidden) VALUES (?1, ?2, ?3, 'saved conversation', 'claude', '/test', '2026-01-01T00:00:00Z', '2026-01-02T00:00:00Z', 1)", rusqlite::params![session, project, workspace])?;
        c.execute("INSERT INTO messages (id, session_id, project_id, workspace_id, provider_msg_id, seq, role, text, at, collected_at) VALUES (?1, ?2, ?3, ?4, 'message', 1, 'assistant', 'Archived records stay searchable', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')", rusqlite::params![message, session, project, workspace])?;
        Ok(())
    }).unwrap();
    let host = Host::new(
        HostInfo {
            host_id: Uuid::new_v4(),
            device_name: "test".into(),
            version: runwick_core::VERSION.into(),
            os: "test".into(),
            arch: "test".into(),
            home: "/test".into(),
            started_at: runwick_core::now(),
            pid: std::process::id(),
            client_id: 1,
            build: String::new(),
        },
        store,
    );
    let runtime = Arc::new(Rt::new(session, Tool::Claude, Size::clamped(80, 24)));
    runtime.lock().phase = Phase::Exited;
    host.sessions.rts.lock().unwrap().insert(session, runtime.clone());
    let (tx, _) = tokio::sync::mpsc::unbounded_channel();
    let client = Arc::new(Client::new(1, tx));
    client.interactive.store(true, Ordering::Relaxed);
    let mut router = Router::default();
    register(&mut router);
    crate::records::register(&mut router);
    (Ctx { host, client }, router, session, runtime)
}

async fn call<M: Method>(ctx: &Ctx, router: &Router, params: M::Params) -> Result<M::Output, RpcError> {
    let out = router.dispatch(ctx.clone(), M::NAME, serde_json::to_value(params).unwrap()).await?;
    Ok(serde_json::from_value(out).unwrap())
}

#[tokio::test]
async fn lifecycle_start_keeps_the_terminal_while_the_database_is_busy_and_clients_detach() {
    let (ctx, _, id, rt) = fixture();
    let folder = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink("/usr/bin/true", folder.path().join("claude")).unwrap();
    let mut session = record::get(&ctx.host.store, id).unwrap().session;
    session.cwd = folder.path().to_str().unwrap().to_owned();
    let overlay = EnvOverlay { set: vec![("PATH".into(), session.cwd.clone())], ..Default::default() };
    let host = &ctx.host;
    let _change = host.sessions.begin_change(id).unwrap();
    std::thread::scope(|scope| {
        let mut worker = None;
        host.store
            .with(|_| {
                worker = Some(scope.spawn(|| {
                    run::start(
                        host,
                        &rt,
                        run::Launch {
                            session: &session,
                            resume: false,
                            initial_prompt: None,
                            chat: false,
                            ask_first: true,
                        },
                        &overlay,
                    )
                }));
                let until = Instant::now() + Duration::from_secs(10);
                while !rt.lock().launch_pending {
                    assert!(Instant::now() < until);
                    std::thread::sleep(Duration::from_millis(5));
                }
                // A disconnect visits every runtime, including a pristine screen without a viewer.
                on_client_gone(host, 19);
                assert_eq!(rt.lock().screen.model().size(), Size::clamped(80, 24));
                Ok(())
            })
            .unwrap();
        worker.unwrap().join().unwrap().unwrap();
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while rt.lock().run_active() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(record::get(&host.store, id).unwrap().session.exit_code, Some(0));
}

#[tokio::test]
async fn lifecycle_start_record_precedes_exec_and_failed_restarts_preserve_the_previous_record() {
    use std::os::unix::fs::PermissionsExt;
    let (ctx, router, old, _) = fixture();
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().to_str().unwrap();
    let binary = folder.path().join("claude");
    let program = "#!/bin/sh\necho started > \"$RUNWICK_SESSION_ID\"\nexec /bin/sleep 60\n";
    std::fs::write(&binary, program).unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    let use_bin_dir = |dir: &std::path::Path| {
        let search_path = dir.to_str().unwrap().to_owned();
        ctx.host.sessions.set_env_hook(Arc::new(move |_| EnvOverlay {
            version: 5,
            set: vec![("PATH".into(), search_path.clone())],
            unset: vec![],
        }));
    };
    use_bin_dir(folder.path());
    ctx.host
        .store
        .with(|c| {
            c.execute(
                "UPDATE sessions SET cwd=?1, provider_conv_id='original', exit_code=9 WHERE id=?2",
                rusqlite::params![path, old],
            )?;
            c.execute("UPDATE workspaces SET path=?1", [path])?;
            c.execute_batch(
                "CREATE TRIGGER refuse_start BEFORE UPDATE OF was_running ON sessions
            WHEN NEW.was_running=1 AND NEW.title <> 'unaffected' BEGIN SELECT RAISE(ABORT, 'start unavailable'); END",
            )
        })
        .unwrap();
    let previous = record::get(&ctx.host.store, old).unwrap().session;
    let start = |title: &str| StartSession {
        workspace_id: previous.workspace_id,
        tool: Tool::Claude,
        title: Some(title.to_owned()),
        parent_id: None,
        role: None,
        initial_prompt: None,
        cols: 80,
        rows: 24,
        chat: false,
    };
    let restart = |id| Restart { id, resume: false, cols: 80, rows: 24 };
    let unlaunched = |info: &SessionInfo| {
        let id = info.session.id;
        assert_eq!(info.live.as_ref().unwrap().error_kind, Some(StartErrorKind::SpawnFailed));
        assert!(info.live.as_ref().unwrap().pid.is_none() && !info.session.interrupted);
        assert!(!ctx.host.sessions.tokens.lock().unwrap().values().any(|session| *session == id));
        assert!(!record::get(&ctx.host.store, id).unwrap().was_running);
        assert!(!folder.path().join(id.to_string()).exists());
    };
    let new = call::<SessionsStart>(&ctx, &router, start("blocked")).await.unwrap();
    let old_result = call::<SessionsRestart>(&ctx, &router, restart(old)).await.unwrap();
    for failed in [&new, &old_result] {
        unlaunched(failed);
        assert!(failed.live.as_ref().unwrap().error.as_deref().unwrap().contains("시작 기록"));
        assert_eq!(ctx.host.sessions.get(failed.session.id).unwrap().lock().run_seq, 0);
    }
    assert_eq!(old_result.session, previous);
    let good = call::<SessionsStart>(&ctx, &router, start("unaffected")).await.unwrap();
    let pid = good.live.unwrap().pid.unwrap();
    assert!(pty::proc(pid).is_some());
    assert!(record::get(&ctx.host.store, good.session.id).unwrap().was_running);
    ctx.host.store.with(|c| c.execute_batch("DROP TRIGGER refuse_start")).unwrap();

    // Leave the running session's executable in place. Later launches use a separate
    // installation, first with a missing interpreter and then with the recovered program.
    let retry_dir = tempfile::tempdir().unwrap();
    let retry_binary = retry_dir.path().join("claude");
    std::fs::write(&retry_binary, "#!/missing-runwick-test-interpreter\n").unwrap();
    std::fs::set_permissions(&retry_binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    use_bin_dir(retry_dir.path());
    let exec_error = call::<SessionsRestart>(&ctx, &router, restart(old)).await.unwrap();
    unlaunched(&exec_error);
    assert_eq!(exec_error.session, previous);
    ctx.host.store.with(|c| c.execute_batch("CREATE TRIGGER defer_restore BEFORE UPDATE OF was_running ON sessions
        WHEN NEW.was_running=0 AND NEW.title='saved conversation' BEGIN SELECT RAISE(ABORT, 'rollback unavailable'); END")).unwrap();
    let waiting = call::<SessionsRestart>(&ctx, &router, restart(old)).await.unwrap();
    unlaunched(&waiting);
    assert_eq!(waiting.session, previous);
    ctx.host.store.with(|c| c.execute_batch("DROP TRIGGER defer_restore")).unwrap();
    assert_eq!(record::get(&ctx.host.store, old).unwrap().session, previous);
    std::fs::write(&retry_binary, program).unwrap();
    for before in [new, exec_error] {
        let id = before.session.id;
        let req = RestartObserved { restart: restart(id), expected: ExpectedRun::ended(&before) };
        let retry = call::<SessionsRestartObserved>(&ctx, &router, req).await.unwrap();
        assert_eq!(retry.live.as_ref().unwrap().run.unwrap().seq, 1);
        assert!(retry.live.as_ref().unwrap().pid.is_some());
        assert!(record::get(&ctx.host.store, id).unwrap().was_running);
        assert!(ctx.host.sessions.tokens.lock().unwrap().values().any(|session| *session == id));
        if id == old {
            assert_ne!(retry.session.provider_conv_id, previous.provider_conv_id);
        }
        call::<SessionsStop>(&ctx, &router, Stop { id, force: true }).await.unwrap();
        assert!(!record::get(&ctx.host.store, id).unwrap().was_running);
    }
    assert!(pty::proc(pid).is_some());
    call::<SessionsStop>(&ctx, &router, Stop { id: good.session.id, force: true }).await.unwrap();
}

#[tokio::test]
async fn another_window_can_retry_the_same_provider_conversation_after_exec_fails() {
    let (ctx, router, id, _) = fixture();
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().to_str().unwrap().to_owned();
    ctx.host
        .store
        .with(|c| {
            c.execute(
                "UPDATE sessions SET cwd=?1, provider_conv_id='saved-id' WHERE id=?2",
                rusqlite::params![path, id],
            )
        })
        .unwrap();
    ctx.host
        .sessions
        .set_env_hook(Arc::new(move |_| EnvOverlay { set: vec![("PATH".into(), path.clone())], ..Default::default() }));
    let restart = Restart { id, resume: true, cols: 80, rows: 24 };
    let original = record::get(&ctx.host.store, id).unwrap().session;
    let broken = call::<SessionsRestart>(&ctx, &router, restart.clone()).await.unwrap();
    assert_eq!(broken.live.as_ref().unwrap().error_kind, Some(StartErrorKind::NotInstalled));
    assert_eq!(broken.session, original);

    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let client = Arc::new(Client::new(2, tx));
    client.interactive.store(true, Ordering::Relaxed);
    let second = Ctx { client, host: ctx.host.clone() };
    let seen = call::<SessionsGet>(&second, &router, ById { id }).await.unwrap();
    assert_eq!(seen.live.as_ref().unwrap().retry_resume, Some(true));
    // Observe the real provider argv on its PTY without booting an additional shell.
    std::os::unix::fs::symlink("/bin/echo", folder.path().join("claude")).unwrap();
    let retry = RestartObserved { restart, expected: ExpectedRun::ended(&seen) };
    let running = call::<SessionsRestartObserved>(&second, &router, retry).await.unwrap();
    assert_eq!(running.session.provider_conv_id, original.provider_conv_id);
    assert!(running.live.unwrap().last_run.is_some());
    let rt = ctx.host.sessions.get(id).unwrap();
    tokio::time::timeout(Duration::from_secs(15), async {
        while rt.lock().run_active() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the argument probe should finish writing to its terminal");
    assert_eq!(record::get(&ctx.host.store, id).unwrap().session.exit_code, Some(0));
    let output = rt.lock().screen.text(10).unwrap();
    assert!(output.lines().any(|line| line.trim_start().ends_with("--resume saved-id")), "{output}");
}

#[tokio::test]
async fn archive_keeps_records_searchable_and_restore_preserves_ended_hidden_session() {
    let (ctx, router, id, _) = fixture();
    let original = record::get(&ctx.host.store, id).unwrap().session;
    let query = SessionQuery { workspace_id: Some(original.workspace_id), include_hidden: true, ..Default::default() };
    call::<SessionsUpdate>(&ctx, &router, SessionUpdate { id, archived: Some(true), ..Default::default() })
        .await
        .unwrap();
    assert!(call::<SessionsList>(&ctx, &router, query.clone()).await.unwrap().is_empty());
    let archived =
        call::<SessionsList>(&ctx, &router, SessionQuery { include_archived: true, ..query.clone() }).await.unwrap();
    assert_eq!(archived.len(), 1);
    assert!(archived[0].session.archived);
    let found = call::<RecordsSearch>(&ctx, &router, SearchQuery { text: "searchable".into(), ..Default::default() })
        .await
        .unwrap();
    assert_eq!(found.total, 1);
    let context =
        call::<RecordsContext>(&ctx, &router, ContextQuery { anchor: Anchor::SessionEnd { id }, before: 30, after: 0 })
            .await
            .unwrap();
    assert_eq!(context.session_id, id);
    let restored =
        call::<SessionsUpdate>(&ctx, &router, SessionUpdate { id, archived: Some(false), ..Default::default() })
            .await
            .unwrap();
    assert_eq!(restored, original);
    assert_eq!(call::<SessionsList>(&ctx, &router, query).await.unwrap().len(), 1);
}

#[tokio::test]
async fn archive_rechecks_runtime_and_rejects_agent_clients() {
    let (ctx, router, id, runtime) = fixture();
    let update = || SessionUpdate { id, archived: Some(true), ..Default::default() };
    for phase in [Phase::Starting, Phase::Running] {
        runtime.lock().phase = phase;
        assert_eq!(call::<SessionsUpdate>(&ctx, &router, update()).await.unwrap_err().code, codes::BUSY);
        assert!(!record::get(&ctx.host.store, id).unwrap().session.archived);
    }
    runtime.lock().phase = Phase::Exited;
    runtime.lock().leftovers.push("sleep (pid 7)".into());
    assert_eq!(call::<SessionsUpdate>(&ctx, &router, update()).await.unwrap_err().code, codes::BUSY);
    runtime.lock().leftovers.clear();
    ctx.client.interactive.store(false, Ordering::Relaxed);
    assert_eq!(call::<SessionsUpdate>(&ctx, &router, update()).await.unwrap_err().code, codes::DENIED);
    assert!(!record::get(&ctx.host.store, id).unwrap().session.archived);
}

#[tokio::test]
async fn unfinished_exit_and_pending_start_cannot_be_replaced_or_archived() {
    let (ctx, router, id, rt) = fixture();
    let folder = tempfile::tempdir().unwrap();
    ctx.host
        .store
        .with(|c| {
            c.execute("UPDATE sessions SET cwd=?1 WHERE id=?2", rusqlite::params![folder.path().to_str().unwrap(), id])
        })
        .unwrap();
    // The PTY waiter has released the child and is still writing its end record.
    rt.lock().phase = Phase::Running;
    assert_eq!(
        call::<SessionsRestart>(&ctx, &router, Restart { id, resume: false, cols: 80, rows: 24 })
            .await
            .unwrap_err()
            .code,
        codes::BUSY
    );
    assert_eq!(call::<SessionsStop>(&ctx, &router, Stop { id, force: true }).await.unwrap_err().code, codes::BUSY);
    assert_eq!(ctx.host.sessions.begin_shutdown(false).unwrap_err().code, codes::BUSY);
    rt.lock().phase = Phase::Exited;
    let starting = ctx.host.sessions.begin_change(id).unwrap();
    assert_eq!(
        call::<SessionsUpdate>(&ctx, &router, SessionUpdate { id, archived: Some(true), ..Default::default() })
            .await
            .unwrap_err()
            .code,
        codes::BUSY
    );
    assert_eq!(ctx.host.sessions.begin_shutdown(true).unwrap_err().code, codes::BUSY);
    assert_eq!(ctx.host.sessions.begin_shutdown(false).unwrap_err().code, codes::BUSY);
    drop(starting);
    let _shutdown = ctx.host.sessions.begin_shutdown(false).unwrap();
    assert!(ctx.host.sessions.begin_change(Uuid::new_v4()).is_err());
}

#[tokio::test]
async fn a_program_that_outlived_an_earlier_host_does_not_keep_runwick_from_quitting() {
    let (ctx, _, id, _) = fixture();
    // A process is only recognised by the database file it was recorded in.
    let home = tempfile::tempdir().unwrap();
    let db = home.path().join("runwick.db");
    ctx.host.store.with(|c| c.execute("VACUUM INTO ?1", [db.to_str().unwrap()])).unwrap();
    let host = Host::new(ctx.host.info.clone(), Store::open(&db).unwrap());
    let mut child = std::process::Command::new("/bin/sleep").arg("20").spawn().unwrap();
    host.store.with(|c| survivors::record(c, id, Uuid::new_v4(), child.id())).unwrap();
    assert_eq!(survivors::reject(&host, id).unwrap_err().code, codes::BUSY);
    assert!(crate::meta::shutdown(&host, false).await.unwrap().stopped.is_empty());
    assert!(child.try_wait().unwrap().is_none(), "it is left alone");
    child.kill().unwrap();
    child.wait().unwrap();
}

#[tokio::test]
async fn activity_query_preserves_interrupted_unread_failed_and_collaboration_rows() {
    let (ctx, router, id, rt) = fixture();
    let query = SessionQuery { activity_for: Some(Vec::new()), include_hidden: true, ..Default::default() };
    let rows = |q| call::<SessionsList>(&ctx, &router, q);
    assert!(rows(query.clone()).await.unwrap().is_empty());
    let participant = SessionQuery { activity_for: Some(vec![id, id]), ..query.clone() };
    assert_eq!(rows(participant).await.unwrap().len(), 1);
    rt.lock().ever_ran = true;
    rt.lock().unread = true;
    assert!(rows(query.clone()).await.unwrap()[0].live.as_ref().unwrap().unread);
    rt.lock().unread = false;
    rt.lock().error = Some((StartErrorKind::SpawnFailed, "합성 오류".into()));
    assert_eq!(rows(query.clone()).await.unwrap()[0].session.id, id);
    rt.lock().error = None;
    ctx.host.sessions.rts.lock().unwrap().remove(&id);
    record::record_start(&ctx.host.store, id, &runwick_core::now(), 0, None, ctx.host.instance_id, || {
        Ok::<_, ()>(((), 0))
    })
    .unwrap()
    .unwrap();
    assert!(rows(query.clone()).await.unwrap()[0].session.interrupted);
    assert!(rows(SessionQuery { include_hidden: false, ..query }).await.unwrap().is_empty());
}

#[tokio::test]
async fn only_conversations_the_person_started_go_on_after_the_host_stopped_them() {
    let (ctx, router, id, _) = fixture();
    ctx.host.sessions.rts.lock().unwrap().remove(&id);
    let get = || call::<SessionsGet>(&ctx, &router, runwick_core::api::projects::ById { id });
    let sql = |set: &str| ctx.host.store.with(|c| c.execute(&format!("UPDATE sessions SET {set}"), [])).unwrap();
    // Ended by itself or by the person.
    sql("provider_conv_id='c'");
    assert!(!get().await.unwrap().session.continues);
    for (change, goes_on) in [
        ("tool='claude'", true),
        ("tool='shell'", false),
        ("tool='codex', provider_conv_id=NULL", false),
        ("provider_conv_id='c', parent_id=x'01020304050607080102030405060708'", false),
        ("parent_id=NULL, archived=1", false),
        ("archived=0", true),
    ] {
        sql(&format!("was_running=0, {change}"));
        keep_for_next_start(&ctx.host, &[id]);
        assert_eq!(get().await.unwrap().session.continues, goes_on, "{change}");
    }
    // Not one of the sessions this stop ended.
    sql("was_running=0");
    keep_for_next_start(&ctx.host, &[]);
    assert!(!get().await.unwrap().session.continues);
}
