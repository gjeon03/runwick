//! The launch transaction at process and storage boundaries.
use super::*;
use crate::store::Store;
use std::path::Path;
use std::process::{Child, Command};

const CHILD_RUN: &str = "sessions::start_tests::crash_fixture";

fn await_ready(file: &Path, child: &mut Child) {
    let end = Instant::now() + Duration::from_secs(15);
    while !file.exists() {
        assert!(child.try_wait().unwrap().is_none(), "fixture exited before the requested boundary");
        assert!(Instant::now() < end, "fixture did not reach the requested boundary");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
#[ignore = "child process for the start crash test"]
fn crash_fixture() {
    let dir = std::path::PathBuf::from(std::env::var_os("RUNWICK_START_CRASH_FIXTURE").unwrap());
    let phase = std::env::var("RUNWICK_START_CRASH_PHASE").unwrap();
    let store = Store::open(&dir.join("runwick.db")).unwrap();
    let id = store.with(|c| c.query_row("SELECT id FROM sessions", [], |r| r.get(0))).unwrap();
    let ready = dir.join("ready");
    let started = record::record_start(&store, id, &runwick_core::now(), 4, Some("next"), Uuid::nil(), || {
        if phase == "uncommitted" {
            say(&ready, "transaction in progress");
            loop {
                std::thread::park();
            }
        }
        let program = if phase == "failed" { "/nonexistent-runwick-test-program" } else { "/bin/sleep" };
        Command::new(program).arg("60").spawn().map(|c| {
            let pid = c.id();
            (c, pid)
        })
    })
    .unwrap();
    match (phase.as_str(), started) {
        ("failed", Err(_)) => say(&ready, "exec failed"),
        ("confirmed", Ok(child)) => {
            // The parent reaps its host and cleans up the real test process after checking it.
            say(&ready, &child.id().to_string());
        }
        _ => panic!("unexpected start outcome"),
    }
    loop {
        std::thread::park();
    }
}

/// The parent kills this process as soon as the file is there, so it appears complete.
fn say(file: &Path, text: &str) {
    let partial = file.with_extension("partial");
    std::fs::write(&partial, text).unwrap();
    std::fs::rename(partial, file).unwrap();
}

#[test]
fn host_kill_at_start_preserves_the_record_and_only_a_committed_run_is_interrupted() {
    let dir = tempfile::tempdir().unwrap();
    let (ctx, _, id, _) = super::archive_tests::fixture();
    let db = dir.path().join("runwick.db");
    ctx.host
        .store
        .with(|c| {
            c.execute(
                "UPDATE sessions SET provider_conv_id='previous', exit_code=19, env_version=3 WHERE id=?1",
                [id],
            )?;
            c.execute_batch(
                "CREATE TRIGGER refuse_compensation BEFORE UPDATE OF was_running ON sessions
            WHEN NEW.was_running=0 BEGIN SELECT RAISE(ABORT, 'cannot write the old row'); END",
            )?;
            c.execute("VACUUM INTO ?1", [db.to_str().unwrap()])?;
            Ok(())
        })
        .unwrap();
    let previous = record::get(&ctx.host.store, id).unwrap().session;
    for phase in ["failed", "uncommitted", "confirmed"] {
        let ready = dir.path().join("ready");
        let mut helper = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", CHILD_RUN, "--ignored"])
            .env("RUNWICK_HOME", dir.path())
            .env("RUNWICK_START_CRASH_FIXTURE", dir.path())
            .env("RUNWICK_START_CRASH_PHASE", phase)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        await_ready(&ready, &mut helper);
        if phase == "uncommitted" {
            // This is the backup archive's snapshot operation on a separate read connection.
            let snapshot = dir.path().join("backup.db");
            let reader =
                rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
            reader.execute("VACUUM INTO ?1", [snapshot.to_str().unwrap()]).unwrap();
            let backed_up = record::get(&Store::open(&snapshot).unwrap(), id).unwrap();
            assert!(!backed_up.was_running);
            assert_eq!(backed_up.session, previous);
        }
        helper.kill().unwrap();
        helper.wait().unwrap();
        let rebooted = Store::open(&db).unwrap();
        let stored = record::get(&rebooted, id).unwrap();
        if phase == "confirmed" {
            let pid: i32 = std::fs::read_to_string(&ready).unwrap().parse().unwrap();
            assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
            assert!(stored.was_running && stored.session.ended_at.is_none());
            assert_eq!(stored.session.provider_conv_id.as_deref(), Some("next"));
            assert_eq!(record::interrupted_ids(&rebooted).unwrap(), vec![id]);
            rebooted.with(|c| c.execute_batch("DROP TRIGGER refuse_compensation")).unwrap();
            record::mark_ended(&rebooted, id, Uuid::nil(), &runwick_core::now(), Some(0)).unwrap();
            assert!(record::interrupted_ids(&Store::open(&db).unwrap()).unwrap().is_empty());
        } else {
            assert!(!stored.was_running);
            assert_eq!(stored.session, previous);
            assert!(record::interrupted_ids(&rebooted).unwrap().is_empty());
        }
        std::fs::remove_file(ready).unwrap();
    }
}

#[test]
fn failed_commit_reaps_the_unpublished_pty_and_its_family() {
    let (ctx, _, id, _) = super::archive_tests::fixture();
    let previous = record::get(&ctx.host.store, id).unwrap().session;
    ctx.host
        .store
        .with(|c| {
            c.execute_batch(
                "CREATE TABLE reject_commit
        (missing BLOB REFERENCES sessions(id) DEFERRABLE INITIALLY DEFERRED);
        CREATE TRIGGER invalidate_start AFTER UPDATE OF was_running ON sessions WHEN NEW.was_running=1
        BEGIN INSERT INTO reject_commit VALUES (randomblob(16)); END",
            )
        })
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let token = Manager::new_token();
    let spec = pty::Spec {
        program: "/bin/sh".into(),
        args: vec!["-c".into(), "trap '' HUP; /bin/sleep 30 & echo $! > child; wait".into()],
        env: vec![(runwick_core::paths::ENV_SESSION_TOKEN.into(), token.clone())],
        cwd: dir.path().to_owned(),
        piped: false,
    };
    let mut pids = None;
    let result = record::record_start(&ctx.host.store, id, &runwick_core::now(), 5, None, ctx.host.instance_id, || {
        let child = pty::spawn(&spec, 80, 24)?;
        let pid = child.child.id();
        let pending = pty::Pending::new(child, &token);
        let until = Instant::now() + Duration::from_secs(5);
        let job = loop {
            if let Some(job) =
                std::fs::read_to_string(dir.path().join("child")).ok().and_then(|s| s.trim().parse::<u32>().ok())
            {
                break job;
            }
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(10));
        };
        pids = Some((pid, job));
        Ok::<_, std::io::Error>((pending, pid))
    });
    assert!(result.is_err());
    let (pid, job) = pids.unwrap();
    assert!(pty::proc(pid).is_none() && pty::proc(job).is_none(), "a failed commit must not leave a live process");
    assert_eq!(ctx.host.sessions.session_for_token(&token), None);
    assert_eq!(record::get(&ctx.host.store, id).unwrap().session, previous);
}

#[test]
fn recovery_requires_current_boot_database_and_pid_birth_or_both_legacy_markers() {
    let dir = tempfile::tempdir().unwrap();
    let copy = tempfile::tempdir().unwrap();
    let (ctx, _, id, _) = super::archive_tests::fixture();
    let open = |home: &Path| {
        let db = home.join("runwick.db");
        ctx.host
            .store
            .with(|c| {
                c.execute("UPDATE sessions SET was_running=1", [])?;
                c.execute("VACUUM INTO ?1", [db.to_str().unwrap()])
            })
            .unwrap();
        Host::new(ctx.host.info.clone(), Store::open(&db).unwrap())
    };
    let first = open(dir.path());
    let other = open(copy.path());
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "sessions::pty::tests::sleeper", "--ignored"])
        .env(runwick_core::paths::ENV_HOME, dir.path())
        .env(runwick_core::paths::ENV_SESSION_ID, id.to_string())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id();
    survivors::recover(&first).unwrap();
    survivors::recover(&other).unwrap();
    let legacy = session_info(&first, id).unwrap();
    let wrong_home = session_info(&other, id).unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(legacy.surviving_run.unwrap().pid, pid);
    assert!(wrong_home.surviving_run.is_none());
    assert!(session_info(&first, id).unwrap().surviving_run.is_none());

    let pid = std::process::id();
    first
        .store
        .with(|c| {
            survivors::record(c, id, first.instance_id, pid)?;
            assert_eq!(survivors::recorded(c, id)?.unwrap().pid, pid);
            c.execute("UPDATE session_processes SET scope='earlier OS boot'", [])?;
            assert!(survivors::recorded(c, id)?.is_none());
            survivors::record(c, id, first.instance_id, pid)?;
            c.execute("UPDATE session_processes SET birth=birth+1", [])?;
            assert!(survivors::recorded(c, id)?.is_none());
            Ok(())
        })
        .unwrap();
}

#[test]
#[ignore = "subprocess that creates a detached job after the recovery scan"]
fn late_job_fixture() {
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;

    let until = Instant::now() + Duration::from_secs(30);
    while !Path::new("spawn-job").exists() {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", "sessions::pty::tests::sleeper", "--ignored"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    #[expect(
        clippy::zombie_processes,
        reason = "the leader has to exit first; the test subsequently ends the detached job"
    )]
    let job = command.spawn().unwrap();
    std::fs::write("late-job-pid", job.id().to_string()).unwrap();
}

#[tokio::test]
async fn detached_job_created_after_boot_stays_visible_and_blocks_restart_until_it_exits() {
    use runwick_core::paths::{ENV_HOME, ENV_SESSION_ID};

    for first_check in ["poll", "lookup", "race", "restart"] {
        let home = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let (ctx, _, id, _) = super::archive_tests::fixture();
        let db = home.path().join("runwick.db");
        ctx.host
            .store
            .with(|c| {
                c.execute("UPDATE sessions SET was_running=1, tool='shell', cwd=?1", [home.path().to_str().unwrap()])?;
                c.execute("VACUUM INTO ?1", [db.to_str().unwrap()])
            })
            .unwrap();
        let host = Host::new(ctx.host.info.clone(), Store::open(&db).unwrap());
        let launch = |test: &str, marked_home: &Path| {
            Command::new(std::env::current_exe().unwrap())
                .args(["--exact", test, "--ignored"])
                .env(ENV_HOME, marked_home)
                .env(ENV_SESSION_ID, id.to_string())
                .current_dir(home.path())
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap()
        };
        let mut leader = launch("sessions::start_tests::late_job_fixture", home.path());
        host.store.with(|c| survivors::record(c, id, Uuid::new_v4(), leader.id())).unwrap();
        survivors::recover(&host).unwrap();
        assert_eq!(session_info(&host, id).unwrap().surviving_run.unwrap().pid, leader.id());

        // Same session marker from a different home must never extend the block.
        let mut bystander = launch("sessions::pty::tests::sleeper", other.path());
        std::fs::write(home.path().join("spawn-job"), "").unwrap();
        assert!(leader.wait().unwrap().success());
        let pid = std::fs::read_to_string(home.path().join("late-job-pid")).unwrap().parse().unwrap();
        let job = pty::proc(pid).unwrap();
        assert_eq!(unsafe { libc::getsid(pid as i32) }, pid as i32);
        let restart = Restart { id, resume: false, cols: 80, rows: 24 };
        match first_check {
            "poll" => {
                assert!(host.sessions.survivors.lock().unwrap().poll(Instant::now()).0);
            }
            "lookup" => {
                assert_eq!(session_info(&host, id).unwrap().surviving_run.unwrap().pid, pid);
            }
            "race" => {
                let gate = std::sync::Barrier::new(2);
                std::thread::scope(|scope| {
                    let query = scope.spawn(|| {
                        gate.wait();
                        session_info(&host, id).unwrap().surviving_run.unwrap().pid
                    });
                    gate.wait();
                    assert_eq!(survivors::reject(&host, id).unwrap_err().code, codes::BUSY);
                    assert_eq!(query.join().unwrap(), pid);
                });
            }
            _ => {
                assert_eq!(restart_expected(host.clone(), restart.clone(), None).await.unwrap_err().code, codes::BUSY);
            }
        }
        let info = session_info(&host, id).unwrap();
        assert_eq!(info.surviving_run.as_ref().unwrap().pid, pid);
        let err = restart_expected(host.clone(), restart.clone(), Some(ExpectedRun::ended(&info))).await.unwrap_err();
        assert_eq!(err.code, codes::BUSY);
        assert!(err.message.contains(&pid.to_string()));
        pty::signal(&job, libc::SIGTERM);
        let until = Instant::now() + Duration::from_secs(5);
        while pty::alive(&job) {
            assert!(Instant::now() < until);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let ready = session_info(&host, id).unwrap();
        assert!(ready.surviving_run.is_none());
        let resumed = restart_expected(host.clone(), restart, Some(ExpectedRun::ended(&ready))).await.unwrap();
        assert!(resumed.live.unwrap().pid.is_some());
        stop_session(&host, id, true).await.unwrap();
        assert!(bystander.try_wait().unwrap().is_none());
        bystander.kill().unwrap();
        bystander.wait().unwrap();
    }
}
