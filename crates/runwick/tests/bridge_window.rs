//! A `runwick host --stdio` bridge is a window only inside a real SSH login. Here the real host
//! and the real bridge run from this build; the bridge has `SSH_CONNECTION` set (so it adds the
//! device's window token to the hello it relays) but no `sshd` above it, as when a program in a
//! terminal starts one: the host must refuse it.

use runwick_core::api::env::{EnvSet, SetVar};
use runwick_core::api::host::{Hello, HostHello};
use runwick_core::rpc::{Message, Method, ResBody, RpcError, codes};
use runwick_core::wire::{Decoder, Frame};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const EXE: &str = env!("CARGO_BIN_EXE_runwick");

struct Host {
    child: Child,
    dir: PathBuf,
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A real host on its own short folder (the socket stays there, never in ~/.runwick), with
/// `extra` environment variables.
fn start_host(name: &str, extra: &[(&str, &str)]) -> (Host, PathBuf) {
    let dir = PathBuf::from(format!("/tmp/rwb-{}-{name}", std::process::id()));
    let home = dir.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let child = Command::new(EXE)
        .arg("host")
        .envs(extra.iter().copied())
        .env("RUNWICK_HOME", &home)
        .env("RUNWICK_SOCKET", dir.join("h.sock"))
        .env("SHELL", "/bin/sh")
        .env("HISTFILE", "/dev/null")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let socket = dir.join("h.sock");
    let deadline = Instant::now() + Duration::from_secs(20);
    while UnixStream::connect(&socket).is_err() || !home.join("gui.token").is_file() {
        assert!(Instant::now() < deadline, "host did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    (Host { child, dir }, home)
}

/// Requests through a bridge process; returns each response by id.
fn through_bridge(
    home: &PathBuf,
    ssh: bool,
    requests: Vec<(u64, &str, serde_json::Value)>,
) -> Vec<Result<(), RpcError>> {
    let mut cmd = Command::new(EXE);
    let socket = home.parent().unwrap().join("h.sock");
    cmd.args(["host", "--stdio"]).env("RUNWICK_HOME", home).env("RUNWICK_SOCKET", socket);
    if ssh {
        cmd.env("SSH_CONNECTION", "192.0.2.1 50000 192.0.2.2 22");
    } else {
        cmd.env_remove("SSH_CONNECTION");
    }
    let mut bridge = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
    let mut stdin = bridge.stdin.take().unwrap();
    for (id, method, params) in &requests {
        let f = Frame::Message(Message::Req { id: *id, method: (*method).into(), params: params.clone() });
        stdin.write_all(&f.encode().unwrap()).unwrap();
        stdin.flush().unwrap();
        // One at a time, so the hello is settled before the next request is read.
        std::thread::sleep(Duration::from_millis(200));
    }
    let mut stdout = bridge.stdout.take().unwrap();
    let mut dec = Decoder::new();
    let mut got: Vec<Option<Result<(), RpcError>>> = vec![None; requests.len()];
    let mut buf = [0u8; 65536];
    while got.iter().any(Option::is_none) {
        let n = stdout.read(&mut buf).unwrap();
        assert!(n > 0, "bridge closed");
        dec.push(&buf[..n]);
        while let Some(f) = dec.next_frame().unwrap() {
            if let Frame::Message(Message::Res { id, body }) = f
                && let Some(i) = requests.iter().position(|r| r.0 == id)
            {
                got[i] = Some(match body {
                    ResBody::Ok(_) => Ok(()),
                    ResBody::Err(e) => Err(e),
                });
            }
        }
    }
    drop(stdin);
    let _ = bridge.kill();
    let _ = bridge.wait();
    got.into_iter().map(Option::unwrap).collect()
}

fn hello() -> serde_json::Value {
    let h = Hello { client: "remote window".into(), version: "0".into(), interactive: true, token: None };
    serde_json::to_value(h).unwrap()
}

fn set_var() -> serde_json::Value {
    serde_json::to_value(SetVar { key: "RW_BRIDGE".into(), value: Some("1".into()), ..Default::default() }).unwrap()
}

#[test]
fn a_bridge_outside_an_ssh_login_is_not_a_window() {
    let (_host, home) = start_host("bridge", &[]);
    for ssh in [true, false] {
        let r = through_bridge(&home, ssh, vec![(1, HostHello::NAME, hello()), (2, EnvSet::NAME, set_var())]);
        assert!(r[0].is_ok(), "the hello itself answers");
        let e = r[1].clone().unwrap_err();
        assert_eq!(e.code, codes::DENIED, "SSH_CONNECTION={ssh}: {e:?}");
    }
}

/// This test program (not the Runwick executable) asks to be a window with the token directly.
fn scripted_client(home: &std::path::Path) -> Result<(), RpcError> {
    let socket = home.parent().unwrap().join("h.sock");
    let token = std::fs::read_to_string(home.join("gui.token")).unwrap().trim().to_string();
    let mut s = UnixStream::connect(socket).unwrap();
    let hello = Hello { client: "script".into(), version: "0".into(), interactive: true, token: Some(token) };
    let reqs = [(1u64, HostHello::NAME, serde_json::to_value(hello).unwrap()), (2, EnvSet::NAME, set_var())];
    for (id, method, params) in reqs {
        let f = Frame::Message(Message::Req { id, method: method.into(), params });
        s.write_all(&f.encode().unwrap()).unwrap();
    }
    let mut dec = Decoder::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = s.read(&mut buf).unwrap();
        assert!(n > 0, "host closed");
        dec.push(&buf[..n]);
        while let Some(f) = dec.next_frame().unwrap() {
            if let Frame::Message(Message::Res { id: 2, body }) = f {
                return match body {
                    ResBody::Ok(_) => Ok(()),
                    ResBody::Err(e) => Err(e),
                };
            }
        }
    }
}

/// Not a test of its own: started by the test below as a separate client process with
/// verification hooks in its environment (`RW_HELPER_HOME` set).
#[test]
#[ignore]
fn helper_scripted_client() {
    let Ok(home) = std::env::var("RW_HELPER_HOME") else {
        return;
    };
    let outcome = match scripted_client(std::path::Path::new(&home)) {
        Ok(()) => "ok".to_string(),
        Err(e) => e.code,
    };
    std::fs::write(std::path::Path::new(&home).join("helper.out"), outcome).unwrap();
}

#[test]
fn scripted_clients_with_the_token_are_windows_only_on_a_verification_host() {
    let (_plain, home) = start_host("plain", &[]);
    assert_eq!(scripted_client(&home).unwrap_err().code, codes::DENIED);
    let (_verify, home) = start_host("verify", &[("RUNWICK_TEST_WINDOW_CLIENTS", "1")]);
    scripted_client(&home).unwrap();
    // On a verification host a client started with verification hooks is a window too.
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["helper_scripted_client", "--exact", "--ignored", "--nocapture"])
        .env("RW_HELPER_HOME", &home)
        .env("RUNWICK_UI_STATE", "{}")
        .env("RUNWICK_VERIFY_INPUT", "key:enter")
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(std::fs::read_to_string(home.join("helper.out")).unwrap(), "ok");
}

/// One request after a window hello with the token, from this test program (another build than
/// the host's runwick), returning the raw result.
fn as_other_build(home: &std::path::Path, method: &str, token: bool) -> Result<serde_json::Value, RpcError> {
    let socket = home.parent().unwrap().join("h.sock");
    let token = token.then(|| std::fs::read_to_string(home.join("gui.token")).unwrap().trim().to_string());
    let mut s = UnixStream::connect(socket).unwrap();
    let hello = Hello { client: "other build".into(), version: "0".into(), interactive: true, token };
    let reqs = [(1u64, HostHello::NAME, serde_json::to_value(hello).unwrap()), (2, method, serde_json::Value::Null)];
    for (id, method, params) in reqs {
        let f = Frame::Message(Message::Req { id, method: method.into(), params });
        s.write_all(&f.encode().unwrap()).unwrap();
    }
    let mut dec = Decoder::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = s.read(&mut buf).unwrap();
        assert!(n > 0, "host closed");
        dec.push(&buf[..n]);
        while let Some(f) = dec.next_frame().unwrap() {
            if let Frame::Message(Message::Res { id: 2, body }) = f {
                return match body {
                    ResBody::Ok(v) => Ok(v),
                    ResBody::Err(e) => Err(e),
                };
            }
        }
    }
}

#[test]
fn a_window_of_another_build_is_told_why_and_may_restart_the_host() {
    use runwick_core::api::host::{HostRestartForUpdate, HostWindowStatus, WindowRefusal, WindowStatus};
    let (mut host, home) = start_host("update", &[]);
    let status: WindowStatus =
        serde_json::from_value(as_other_build(&home, HostWindowStatus::NAME, true).unwrap()).unwrap();
    assert_eq!(
        (status.window, status.refusal, status.may_restart),
        (false, Some(WindowRefusal::DifferentBinary), true)
    );
    assert!(status.host_exe.is_some_and(|p| p.ends_with("runwick")));
    // Without the token (an agent or another data folder) the restart is refused.
    assert_eq!(as_other_build(&home, HostRestartForUpdate::NAME, false).unwrap_err().code, codes::DENIED);
    assert!(host.child.try_wait().unwrap().is_none(), "still running");
    // The other build's window asks for it: the host stops its runs and exits.
    as_other_build(&home, HostRestartForUpdate::NAME, true).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while host.child.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "the host did not exit");
        std::thread::sleep(Duration::from_millis(50));
    }
}

// Keep title changes coming until the window shows its first complete list. Then let
// the coalesced refresh catch up with the final rename. The socket carries real RPCs
// and the host's actual changed notifications.
#[cfg(feature = "window")]
fn browse_while_titles_change(hub: &mut runwick_app::client::Hub) {
    use runwick_app::client::HostKey;
    use runwick_core::api::sessions::{SessionQuery, SessionUpdate, SessionsUpdate};
    let key = HostKey::Local;
    let query = SessionQuery { include_hidden: true, ..Default::default() };
    let id = uuid::Uuid::from_u128(1);
    let start = Instant::now();
    let mut rename_at = start;
    let mut writes = 0;
    let mut observed = 0;
    let mut last_write = None;
    loop {
        let (events, _) = hub.pump();
        observed += events
            .iter()
            .filter(|(_, topic, data)| {
                topic == runwick_core::rpc::EVENT_CHANGED
                    && data["topics"].as_array().is_some_and(|v| v.iter().any(|t| t == "sessions"))
            })
            .count();
        let result = hub.session_list(key, &query);
        assert!(result.error.is_none(), "{:?}", result.error);
        if let Some(rows) = result.data {
            assert_eq!(rows.len(), 32_000);
            let row = &rows[0].session;
            assert_eq!(row.id, id);
            if last_write.is_none() {
                assert!(observed > 0, "no title change reached the window during initial loading");
                println!(
                    "32k first visible in {:?} after {writes} title updates ({observed} notifications)",
                    start.elapsed()
                );
                last_write = Some(10.max(writes + 1));
            }
            if last_write == Some(writes) && !result.loading && row.title == format!("새 제목 {writes}") {
                println!("window caught up through {writes} renames at {:?}", start.elapsed());
                break;
            }
        }
        if (result.loading || last_write.is_some())
            && Instant::now() >= rename_at
            && last_write.is_none_or(|end| writes < end)
        {
            writes += 1;
            hub.call::<SessionsUpdate>(
                key,
                SessionUpdate { id, title: Some(format!("새 제목 {writes}")), ..Default::default() },
                |_, _| {},
            );
            rename_at = Instant::now() + Duration::from_millis(400);
        }
        assert!(start.elapsed() < Duration::from_secs(45), "the list never settled after {writes} title changes");
        std::thread::sleep(Duration::from_millis(5));
    }
}

// A separate process binds the window's LocalTransport and token to this synthetic home.
#[cfg(feature = "window")]
#[test]
#[ignore]
fn helper_large_session_window() {
    use runwick_app::client::{HostKey, Hub};
    use runwick_core::api::sessions::SessionQuery;
    let Ok(workspace) = std::env::var("RW_WINDOW_WORKSPACE") else { return };
    let ws: uuid::Uuid = workspace.parse().unwrap();
    let mut hub = Hub::new(Default::default(), EXE.into());
    for (workspace_id, include_archived) in [(None, false), (Some(ws), false), (Some(ws), true)] {
        let q = SessionQuery { workspace_id, include_hidden: true, include_archived, ..Default::default() };
        let deadline = Instant::now() + Duration::from_secs(45);
        let began = Instant::now();
        let rows = loop {
            hub.pump();
            let result = hub.session_list(HostKey::Local, &q);
            assert!(result.error.is_none(), "{:?}", result.error);
            if let Some(list) = result.data {
                break list;
            }
            assert!(Instant::now() < deadline, "paged list did not finish");
            std::thread::sleep(Duration::from_millis(5));
        };
        let elapsed = began.elapsed();
        assert_eq!(rows.len(), if include_archived { 32_001 } else { 32_000 });
        if workspace_id.is_none() {
            let legacy_bytes = serde_json::to_vec(rows.as_ref()).unwrap().len();
            assert!(legacy_bytes > runwick_core::wire::MAX_FRAME);
            println!("legacy result body {legacy_bytes} bytes exceeds the 16 MiB wire limit");
        }
        // All records have the same timestamp; ties at every page boundary must retain UUID order.
        for (i, row) in rows.iter().enumerate() {
            assert_eq!(row.session.id.as_u128(), (i + 1) as u128);
            assert_eq!(row.session.archived, i == 32_000);
            assert_eq!(row.session.workspace_id, ws);
        }
        println!(
            "workspace={} archive={} rows={} elapsed={:?}",
            workspace_id.is_some(),
            include_archived,
            rows.len(),
            elapsed
        );
    }
    hub.disconnect(HostKey::Local);
    let mut fresh_window = Hub::new(Default::default(), EXE.into());
    browse_while_titles_change(&mut fresh_window);
    fresh_window.disconnect(HostKey::Local);
}

#[cfg(feature = "window")]
#[test]
fn window_lists_all_32k_sessions_in_one_workspace_and_its_archive() {
    use runwick_host::{projects, store::Store};
    let home = PathBuf::from(format!("/tmp/rwb-{}-large-list/home", std::process::id()));
    let store = Store::open(&home.join("runwick.db")).unwrap();
    let ws = projects::open_folder(&store, home.to_str().unwrap()).unwrap().workspace;
    store
        .with(|c| {
            c.execute(
                "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<32001)
             INSERT INTO sessions(id,project_id,workspace_id,title,tool,cwd,created_at,hidden,archived)
             SELECT unhex(printf('%032x',i)),?1,?2,'창 목록 시험','shell','/synthetic/workspace',
                    '2026-12-01T00:00:00Z',i%2,i=32001 FROM n",
                (ws.project_id, ws.id),
            )
        })
        .unwrap();
    drop(store);
    let (_host, home) = start_host("large-list", &[("RUNWICK_TEST_WINDOW_CLIENTS", "1")]);
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "helper_large_session_window", "--nocapture"])
        .env("RUNWICK_HOME", &home)
        .env("RUNWICK_SOCKET", home.parent().unwrap().join("h.sock"))
        .env("RW_WINDOW_WORKSPACE", ws.id.to_string())
        .status()
        .unwrap();
    assert!(status.success());
}
