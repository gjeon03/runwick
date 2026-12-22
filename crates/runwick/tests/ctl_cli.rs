//! `runwick ctl` against a real host process and a real socket (temporary home, short paths).
//! The host decides who the caller is from the process: these tests go through that check, from
//! outside the assistant (refused) and from the terminal of an assistant whose CLI is a script.

use runwick_core::api::assistant::{AssistantStart, StartAssistant};
use runwick_core::api::host::{Hello, HostHello};
use runwick_core::api::sessions::Tool;
use runwick_core::rpc::{Message, Method, ResBody, RpcError};
use runwick_core::wire::{Decoder, Frame};
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const EXE: &str = env!("CARGO_BIN_EXE_runwick");

struct Host {
    child: Child,
    dir: PathBuf,
}

impl Host {
    fn home(&self) -> PathBuf {
        self.dir.join("home")
    }

    fn socket(&self) -> PathBuf {
        self.dir.join("h.sock")
    }

    /// `runwick ctl …` from this test program: no assistant, no session.
    fn ctl(&self, args: &[&str]) -> std::process::Output {
        Command::new(EXE)
            .arg("ctl")
            .args(args)
            .env("RUNWICK_HOME", self.home())
            .env("RUNWICK_SOCKET", self.socket())
            .env_remove("RUNWICK_SESSION_ID")
            .env_remove("RUNWICK_SESSION_TOKEN")
            .output()
            .unwrap()
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        // Lets a fake CLI end its wait; then the host and its runs go.
        let _ = std::fs::write(self.dir.join("out").join("stop"), "");
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A host whose login shell is a script that puts `fakebin` first on `PATH`, so that the CLIs it
/// starts are the scripts in there. Everything lives in a short folder under /tmp.
fn start_host(name: &str, claude: Option<&str>) -> Host {
    let dir = PathBuf::from(format!("/tmp/rwc-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let home = dir.join("home");
    let bin = dir.join("fakebin");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(dir.join("out")).unwrap();
    let script = |path: &Path, body: &str| {
        std::fs::write(path, body).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    if let Some(body) = claude {
        script(&bin.join("claude"), body);
    }
    // The host reads its login environment by running `$SHELL -l -i -c <script>`.
    let shell = dir.join("shell");
    script(
        &shell,
        &format!("#!/bin/sh\nshift 3\nPATH={}:/usr/bin:/bin\nexport PATH\nexec /bin/sh -c \"$1\"\n", bin.display()),
    );
    let child = Command::new(EXE)
        .arg("host")
        .env("RUNWICK_HOME", &home)
        .env("RUNWICK_SOCKET", dir.join("h.sock"))
        .env("RUNWICK_TEST_WINDOW_CLIENTS", "1")
        .env("SHELL", &shell)
        .env("HISTFILE", "/dev/null")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let host = Host { child, dir };
    let deadline = Instant::now() + Duration::from_secs(20);
    while UnixStream::connect(host.socket()).is_err() || !home.join("gui.token").is_file() {
        assert!(Instant::now() < deadline, "host did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    host
}

/// A window of the verification host, which stays connected while this value lives.
struct Window {
    s: UnixStream,
    dec: Decoder,
    next: u64,
}

impl Window {
    fn connect(host: &Host) -> Window {
        let token = std::fs::read_to_string(host.home().join("gui.token")).unwrap().trim().to_string();
        let mut w = Window { s: UnixStream::connect(host.socket()).unwrap(), dec: Decoder::new(), next: 1 };
        let hello = Hello { client: "script".into(), version: "0".into(), interactive: true, token: Some(token) };
        w.call(HostHello::NAME, serde_json::to_value(hello).unwrap()).unwrap();
        w
    }

    fn call(&mut self, method: &str, params: serde_json::Value) -> Result<serde_json::Value, RpcError> {
        let id = self.next;
        self.next += 1;
        let f = Frame::Message(Message::Req { id, method: method.into(), params });
        self.s.write_all(&f.encode().unwrap()).unwrap();
        let mut buf = [0u8; 65536];
        loop {
            while let Some(f) = self.dec.next_frame().unwrap() {
                if let Frame::Message(Message::Res { id: rid, body }) = f
                    && rid == id
                {
                    return match body {
                        ResBody::Ok(v) => Ok(v),
                        ResBody::Err(e) => Err(e),
                    };
                }
            }
            let n = self.s.read(&mut buf).unwrap();
            assert!(n > 0, "host closed");
            self.dec.push(&buf[..n]);
        }
    }
}

#[test]
fn ctl_outside_the_assistant_is_refused() {
    let host = start_host("refused", None);
    let out = host.ctl(&["where"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{err}");
    assert!(err.contains("비서에서만"), "{err}");
    assert!(err.starts_with("runwick: "), "{err}");
}

#[test]
fn the_assistants_own_cli_can_call_ctl() {
    // The assistant's CLI is a script on the host's PATH: it runs two read-only commands and
    // writes what they printed and how they ended.
    let out = |name: &str| format!("/tmp/rwc-{}-assist/out/{name}", std::process::id());
    let claude = format!(
        "#!/bin/sh\n\
         runwick ctl where --json > {w_out} 2> {w_err}; echo $? > {w_code}\n\
         runwick ctl projects > {p_out} 2> {p_err}; echo $? > {p_code}\n\
         : > {done}\n\
         while [ ! -e {stop} ]; do sleep 0.2; done\n",
        w_out = out("where.out"),
        w_err = out("where.err"),
        w_code = out("where.code"),
        p_out = out("projects.out"),
        p_err = out("projects.err"),
        p_code = out("projects.code"),
        done = out("done"),
        stop = out("stop"),
    );
    let host = start_host("assist", Some(&claude));
    let mut window = Window::connect(&host);
    let start = StartAssistant { tool: Tool::Claude, inherit_from: None, chat: false, cols: 100, rows: 30 };
    window.call(AssistantStart::NAME, serde_json::to_value(start).unwrap()).unwrap();

    let done = host.dir.join("out").join("done");
    let deadline = Instant::now() + Duration::from_secs(30);
    while !done.is_file() {
        assert!(Instant::now() < deadline, "the assistant's CLI did not finish its commands");
        std::thread::sleep(Duration::from_millis(100));
    }
    let read = |name: &str| std::fs::read_to_string(host.dir.join("out").join(name)).unwrap_or_default();
    for cmd in ["where", "projects"] {
        assert_eq!(read(&format!("{cmd}.code")).trim(), "0", "{cmd}: {}", read(&format!("{cmd}.err")));
    }
    let where_json: serde_json::Value = serde_json::from_str(&read("where.out")).unwrap();
    assert!(where_json.get("window_open").is_some(), "the host's answer, as is: {where_json}");
}
