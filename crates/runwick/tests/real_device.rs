//! A real device over real SSH, by hand (nothing runs without `RW_DEVICE`):
//!
//! `RW_DEVICE=mini RW_DEVICE_EXE=/tmp/try/runwick cargo test -p runwick --test real_device -- --ignored --nocapture`
//!
//! `RW_DEVICE_EXE` is a Runwick of this version there. Make it a script that sets `RUNWICK_HOME`
//! to a temporary folder and execs the real one, so that the device's own data stays untouched:
//! the test starts a shell, and stops the host at the end.

use runwick_core::api::env::{EnvSet, SetVar};
use runwick_core::api::host::{Hello, HostHello, HostShutdown, HostWindowStatus, ShutdownParams};
use runwick_core::api::projects::{ById, OpenFolder, ProjectsOpen};
use runwick_core::api::records::{ConversationQuery, RecordsConversationPage};
use runwick_core::api::sessions::*;
use runwick_core::api::tools::{ToolsList, ToolsQuery};
use runwick_core::rpc::{Message, Method, ResBody, RpcError};
use runwick_core::wire::{Decoder, Frame};
use std::io::{Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(30);

struct Window {
    ssh: Child,
    to: ChildStdin,
    from: mpsc::Receiver<Frame>,
    next: u64,
}

impl Window {
    fn open(device: &str, exe: &str) -> Window {
        let mut ssh = Command::new("ssh")
            .args(["-T", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "--", device])
            .arg(format!("'{exe}' host --stdio"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let (to, mut out) = (ssh.stdin.take().unwrap(), ssh.stdout.take().unwrap());
        let (tx, from) = mpsc::channel();
        std::thread::spawn(move || {
            let (mut dec, mut buf) = (Decoder::new(), [0u8; 65536]);
            while let Ok(n @ 1..) = out.read(&mut buf) {
                dec.push(&buf[..n]);
                while let Ok(Some(f)) = dec.next_frame() {
                    if tx.send(f).is_err() {
                        return;
                    }
                }
            }
        });
        let mut w = Window { ssh, to, from, next: 1 };
        let version = runwick_core::VERSION.to_string();
        let hello = w
            .call::<HostHello>(Hello { client: "device test".into(), version, interactive: true, token: None })
            .unwrap();
        println!("Runwick {} there", hello.version);
        w
    }

    fn call<M: Method>(&mut self, params: M::Params) -> Result<M::Output, RpcError> {
        let id = self.next;
        self.next += 1;
        let params = serde_json::to_value(params).unwrap();
        let req = Frame::Message(Message::Req { id, method: M::NAME.into(), params });
        self.to.write_all(&req.encode().unwrap()).unwrap();
        self.to.flush().unwrap();
        let end = Instant::now() + WAIT;
        loop {
            match self.from.recv_timeout(end.saturating_duration_since(Instant::now())).expect("no answer") {
                Frame::Message(Message::Res { id: i, body }) if i == id => {
                    return match body {
                        ResBody::Ok(v) => Ok(serde_json::from_value(v).unwrap()),
                        ResBody::Err(e) => Err(e),
                    };
                }
                _ => {}
            }
        }
    }

    fn type_in(&mut self, session: SessionId, text: &str) {
        let f = Frame::Input { session, data: text.as_bytes().to_vec() };
        self.to.write_all(&f.encode().unwrap()).unwrap();
        self.to.flush().unwrap();
    }

    fn screen_with(&mut self, id: SessionId, needle: &str) -> String {
        let end = Instant::now() + WAIT;
        loop {
            let text = self.call::<SessionsScreenText>(ScreenQuery { id, scrollback: 200 }).unwrap();
            if text.contains(needle) {
                return text;
            }
            assert!(Instant::now() < end, "no {needle:?} in {text}");
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        let _ = self.ssh.kill();
        let _ = self.ssh.wait();
    }
}

#[test]
#[ignore = "needs a device (RW_DEVICE)"]
fn a_device_is_a_window_away_and_keeps_its_runs() {
    let device = std::env::var("RW_DEVICE").expect("RW_DEVICE");
    let exe = std::env::var("RW_DEVICE_EXE").expect("RW_DEVICE_EXE");
    let began = Instant::now();
    let mut w = Window::open(&device, &exe);
    println!("connected in {:?}", began.elapsed());
    let status = w.call::<HostWindowStatus>(()).unwrap();
    assert!(status.window, "{status:?}");
    w.call::<EnvSet>(SetVar { key: "RW_TRY".into(), value: Some("from-the-window".into()), ..Default::default() })
        .unwrap();
    for t in w.call::<ToolsList>(ToolsQuery::default()).unwrap() {
        println!("{:?}: installed={} version={:?} auth={:?} {:?}", t.tool, t.installed, t.version, t.auth, t.path);
    }

    let opened = w.call::<ProjectsOpen>(OpenFolder { path: "/tmp".into() }).unwrap();
    let start = StartSession {
        workspace_id: opened.workspace.id,
        tool: Tool::Shell,
        title: None,
        initial_prompt: None,
        parent_id: None,
        role: None,
        cols: 100,
        rows: 30,
        chat: false,
    };
    let id = w.call::<SessionsStart>(start).unwrap().session.id;
    w.call::<SessionsAttach>(Attach { id, cols: 100, rows: 30, interactive: true }).unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    w.type_in(id, "echo \"$(uname -s) 한글 $RW_TRY $((40+2))\"; sleep 4; echo LATER-$((1+1))\r");
    w.screen_with(id, "한글 from-the-window 42");

    // The connection is gone in the middle of the work; the run goes on by itself.
    drop(w);
    std::thread::sleep(Duration::from_secs(6));
    let began = Instant::now();
    let mut w = Window::open(&device, &exe);
    println!("again in {:?}", began.elapsed());
    let info = w.call::<SessionsGet>(ById { id }).unwrap();
    assert_eq!(info.live.unwrap().phase, Phase::Running);
    println!("{}", w.screen_with(id, "LATER-2").trim_end());

    w.call::<SessionsStop>(Stop { id, force: false }).unwrap();
    assert_ne!(w.call::<SessionsGet>(ById { id }).unwrap().live.unwrap().phase, Phase::Running);
    w.call::<HostShutdown>(ShutdownParams { stop_runs: true }).unwrap();
}

/// Sends one short question to the real CLI there (`RW_DEVICE_TOOL=codex`, else Claude Code; with
/// `RW_DEVICE_CHAT=1` as a chat). `RW_DEVICE_FOLDER`: an empty folder.
#[test]
#[ignore = "asks the real CLI on a device (RW_DEVICE, RW_DEVICE_FOLDER)"]
fn a_cli_answers_on_a_device_and_is_recorded() {
    let tool = if std::env::var("RW_DEVICE_TOOL").is_ok_and(|t| t == "codex") { Tool::Codex } else { Tool::Claude };
    let chat = std::env::var("RW_DEVICE_CHAT").is_ok_and(|v| v == "1");
    let device = std::env::var("RW_DEVICE").expect("RW_DEVICE");
    let exe = std::env::var("RW_DEVICE_EXE").expect("RW_DEVICE_EXE");
    let mut w = Window::open(&device, &exe);
    let path = std::env::var("RW_DEVICE_FOLDER").expect("RW_DEVICE_FOLDER");
    let opened = w.call::<ProjectsOpen>(OpenFolder { path }).unwrap();
    let start = StartSession {
        workspace_id: opened.workspace.id,
        tool,
        title: None,
        initial_prompt: Some("What is 6000+789? Answer with the number only.".into()),
        parent_id: None,
        role: None,
        cols: 100,
        rows: 30,
        chat,
    };
    let id = w.call::<SessionsStart>(start).unwrap().session.id;
    w.call::<SessionsAttach>(Attach { id, cols: 100, rows: 30, interactive: true }).unwrap();
    let end = Instant::now() + Duration::from_secs(60);
    let mut trusted = false;
    let answer = loop {
        let text = w.call::<SessionsScreenText>(ScreenQuery { id, scrollback: 200 }).unwrap();
        // "No, exit" is chosen at first: move to "Yes" and confirm only once it is chosen.
        if !trusted && text.contains("❯ No, exit") {
            w.type_in(id, "\x1b[B");
        } else if !trusted && text.contains("❯ Yes, I trust this folder") {
            w.type_in(id, "\r");
            trusted = true;
        }
        let page = w.call::<RecordsConversationPage>(ConversationQuery { session_id: id, before: None, until: None });
        if let Some(m) = page.unwrap().messages.iter().find(|m| m.text.contains("6789")) {
            break m.text.clone();
        }
        if Instant::now() > end {
            w.call::<SessionsStop>(Stop { id, force: true }).unwrap();
            w.call::<HostShutdown>(ShutdownParams { stop_runs: true }).unwrap();
            panic!("no answer: {text}");
        }
        std::thread::sleep(Duration::from_millis(500));
    };
    println!("recorded answer: {answer}");
    let live = w.call::<SessionsGet>(ById { id }).unwrap();
    println!("conversation {:?}, unread {:?}", live.session.provider_conv_id, live.live.map(|l| l.unread));
    w.call::<SessionsStop>(Stop { id, force: false }).unwrap();
    w.call::<HostShutdown>(ShutdownParams { stop_runs: true }).unwrap();
}

/// Leaves a shell running there, to try updating the device from the app.
#[test]
#[ignore = "leaves a run on a device (RW_DEVICE)"]
fn leave_a_shell_running() {
    let device = std::env::var("RW_DEVICE").expect("RW_DEVICE");
    let mut w = Window::open(&device, &std::env::var("RW_DEVICE_EXE").expect("RW_DEVICE_EXE"));
    let opened = w.call::<ProjectsOpen>(OpenFolder { path: "/tmp".into() }).unwrap();
    let start = StartSession {
        workspace_id: opened.workspace.id,
        tool: Tool::Shell,
        title: Some("오래 도는 작업".into()),
        initial_prompt: None,
        parent_id: None,
        role: None,
        cols: 100,
        rows: 30,
        chat: false,
    };
    w.call::<SessionsStart>(start).unwrap();
}
