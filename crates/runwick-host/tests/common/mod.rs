//! Harness shared by the host's end-to-end tests: fake agent CLIs (shell scripts on the run's
//! PATH), a temporary `RUNWICK_HOME` set once per test binary, and an in-process host driven
//! through the router like a client. Every folder a test makes is removed when the binary exits.

#![allow(dead_code)]

pub mod assistant;
pub mod scratch;

use runwick_core::api::collab::{CollabGet, CollabIdentify, Identify, Request, RequestId};
use runwick_core::api::host::HostInfo;
use runwick_core::api::projects::ById;
use runwick_core::api::sessions::{SessionId, StartSession, Tool};
use runwick_core::rpc::{Method, RpcError};
use runwick_core::wire::Frame;
use runwick_host::collab::engine::{self, Timing};
use runwick_host::host::{Client, Ctx, Host};
use runwick_host::sessions::env::EnvOverlay;
use runwick_host::store::Store;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::mpsc::UnboundedReceiver;

/// A shell function for fake CLIs: `next` reads one input into `$line`, a typed line or a whole
/// bracketed paste, whose lines it trims and joins with spaces. Put it in with `NEXT_INPUT`
/// ([`with_next_input`]). The CLI turns bracketed paste on itself, as the real ones do.
const NEXT_INPUT: &str = r#"esc=$(printf '\033')
next() {
  IFS= read -r line || return 1
  case "$line" in
    "$esc[200~"*)
      all=${line#"$esc[200~"}
      while :; do
        case "$all" in *"$esc[201~"*) break;; esac
        IFS= read -r more || return 1
        all="$all
$more"
      done
      line=$(printf '%s\n' "${all%%"$esc[201~"*}" | sed -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//' | grep -v '^$' | paste -sd ' ' -)
      ;;
  esac
}"#;

/// A fake CLI script with `NEXT_INPUT` in it replaced by the shell function [`NEXT_INPUT`].
pub fn with_next_input(script: &str) -> String {
    script.replace("NEXT_INPUT", NEXT_INPUT)
}

/// A fake agent CLI: shows Claude Code's input box and works on every input (a line, or a whole
/// paste) by printing progress for ~2 s, writes what it got to `got-<n>.txt`, then prints
/// `ANSWER: …`. An input starting with `approve` first shows a Claude-style permission prompt
/// (cleared once answered, like the real dialog). In a folder with a file `snow`, something moves
/// above the box until the first input, as on the start screen of Claude Code 2.1.358 in December.
const FAKE_AGENT: &str = r#"#!/bin/sh
case " $* " in *" stream-json "*) exec "$0-chat" "$@";; esac
stty -echo 2>/dev/null
printf '\033[?2004h'
NEXT_INPUT
n=0
work() {
  n=$((n+1)); i=0
  while [ $i -lt 4 ]; do printf 'working on %s (%s)\r\n' "$1" "$i"; sleep 0.5; i=$((i+1)); done
  case "$1" in
    *edit-existing*) printf 'worker edit\n' > a.txt; printf 'worker edit\n' > codex-hello.txt;;
  esac
  printf '%s\n' "$1" > "got-$n.txt"
  printf 'ANSWER: %s\r\n' "$1"
}
# The input box of Claude Code 2.1.319: `❯` between two rules.
idle() { printf '────────────────────\r\n❯ \r\n────────────────────\r\n'; }
[ -e snow ] && printf 'Welcome\r\n\r\n'
idle
if [ -e snow ]; then ( while :; do printf '\0337\033[1;40H*\0338'; sleep 0.1; done ) & snow=$!; fi
while next; do
  if [ -n "$snow" ]; then kill $snow; snow=; fi
  case "$line" in
    approve*) printf 'Do you want to proceed?\r\n> 1. Yes\r\n  2. No\r\n'; IFS= read -r ans; printf '\033[2J\033[H'; work "$line";;
    hang*) i=0; while [ $i -lt 8 ]; do printf 'program output %s\r\n' "$i"; sleep 0.2; i=$((i+1)); done; IFS= read -r x; work "$x";;
    bell*) printf '\007'; work "$line";;
    *) work "$line";;
  esac
  idle
done
"#;

/// A CLI that starts and then ignores everything (no echo, no output). Raw mode and bracketed
/// paste like a real TUI, so a long first instruction is not cut (with a bell) by the terminal's
/// line limit.
const DEAF_AGENT: &str = "#!/bin/sh\ncase \" $* \" in *\" app-server \"*) exec \"$0-chat\" \"$@\";; esac\nstty raw -echo 2>/dev/null\nprintf '\\033[?2004h› Ask Codex to do anything\\r\\n'\nexec sleep 600\n";

/// Claude Code without a terminal screen: JSON lines, in the order of a real run. It notes the
/// arguments of every start in `started.txt`, and answers `echo: …` except to the words below.
const CHAT_CLAUDE: &str = r#"#!/bin/sh
printf '%s\n' "$*" >> started.txt
say() { printf '%s\n' "$1"; }
partial() { say '{"type":"stream_event","parent_tool_use_id":null,"event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"'"$1"'"}}}'; }
answer() {
  say '{"type":"stream_event","parent_tool_use_id":null,"event":{"type":"message_start"}}'
  partial "echo: "; sleep 0.1; partial "$1"
  say '{"type":"assistant","parent_tool_use_id":null,"message":{"id":"m","content":[{"type":"text","text":"echo: '"$1"'"}]}}'
  say '{"type":"result","subtype":"success","is_error":false,"result":"echo: '"$1"'"}'
}
while IFS= read -r line; do
  case "$line" in
    *'"subtype":"initialize"'*) say '{"type":"control_response","response":{"subtype":"success","request_id":"start","response":{}}}';;
    *'"type":"user"'*)
      text=$(printf '%s' "$line" | sed 's/.*"content":"\([^"]*\)".*/\1/')
      case "$text" in
        ask*)
          say '{"type":"assistant","parent_tool_use_id":null,"message":{"id":"m","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"touch made.txt"}}]}}'
          say '{"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"touch made.txt"}}}'
          IFS= read -r line
          case "$line" in
            *'"behavior":"allow"'*) touch made.txt; answer allowed;;
            *'"subtype":"interrupt"'*) say '{"type":"result","subtype":"error_during_execution","is_error":true}';;
            *) answer denied;;
          esac;;
        slow*) partial "working"; IFS= read -r line; say '{"type":"result","subtype":"error_during_execution","is_error":true}';;
        deaf*) partial "working"; while :; do IFS= read -r line || exit 0; done;;
        die*) echo boom >&2; exit 3;;
        *) answer "$text";;
      esac;;
  esac
done
"#;

/// `codex app-server`, the same way. Without a login while there is a file
/// `logged-out-<session>`: the tests share the folder of the assistant.
const CHAT_CODEX: &str = r#"#!/bin/sh
printf '%s\n' "$*" >> started.txt
login=yes; [ -e "logged-out-$RUNWICK_SESSION_ID" ] && login=
say() { printf '%s\n' "$1"; }
event() { say '{"method":"'"$1"'","params":{"threadId":"'"$thread"'",'"$2"'}}'; }
field() { printf '%s' "$line" | sed 's/.*"'"$1"'":"\([^"]*\)".*/\1/'; }
answer() {
  event item/started '"item":{"type":"agentMessage","id":"m","text":""}'
  event item/agentMessage/delta '"itemId":"m","delta":"echo: "'
  event item/completed '"item":{"type":"agentMessage","id":"m","text":"echo: '"$1"'"}'
  event turn/completed '"turn":{"id":"u","status":"completed"}'
}
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*) say '{"id":"start","result":{}}';;
    *'"method":"account/read"'*)
      # Like the real one, it looks for a login only when it starts.
      if [ -n "$login" ]; then say '{"id":"account","result":{"account":{"type":"chatgpt"},"requiresOpenaiAuth":true}}'
      else say '{"id":"account","result":{"account":null,"requiresOpenaiAuth":true}}'; fi;;
    *'"method":"thread/start"'*) thread=$( (cat /proc/sys/kernel/random/uuid 2>/dev/null || uuidgen) | tr A-Z a-z); say '{"id":"thread","result":{"thread":{"id":"'"$thread"'"}}}';;
    *'"method":"thread/resume"'*) thread=$(field threadId); echo "resumed $thread" >> started.txt
      # A conversation is saved with its first message, not before.
      if [ -e "rollout-$thread" ]; then say '{"id":"thread","result":{"thread":{"id":"'"$thread"'"}}}'
      else say '{"id":"thread","error":{"code":-32600,"message":"no rollout found for thread id '"$thread"'"}}'; fi;;
    *'"method":"turn/start"'*)
      text=$(field text); : > "rollout-$thread"
      say '{"id":"turn","result":{"turn":{"id":"u"}}}'
      event turn/started '"turn":{"id":"u"}'
      case "$text" in
        ask*)
          say '{"id":5,"method":"item/commandExecution/requestApproval","params":{"threadId":"'"$thread"'","itemId":"c","command":"make"}}'
          IFS= read -r line
          case "$line" in *'"decision":"accept"'*) answer allowed;; *) answer denied;; esac;;
        slow*) IFS= read -r line; event turn/completed '"turn":{"id":"u","status":"interrupted"}';;
        *) answer "$text";;
      esac;;
  esac
done
"#;

pub struct Env {
    pub bin: PathBuf,
    pub claude: PathBuf,
    pub codex: PathBuf,
}

pub fn env() -> &'static Env {
    static ENV: OnceLock<Env> = OnceLock::new();
    ENV.get_or_init(|| {
        let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(env!("CARGO_CRATE_NAME"));
        // Each run gets its own folder below; never clear the shared root (another test run of
        // this binary may be using it at the same time). Kept short: the socket path has a limit.
        std::fs::create_dir_all(&root).unwrap();
        let dir = scratch::process_dir(&root, "p");
        let home = dir.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let claude = dir.join("claude");
        std::fs::create_dir_all(&claude).unwrap();
        let codex = dir.join("codex");
        std::fs::create_dir_all(&codex).unwrap();
        let bin = dir.join("fakebin");
        std::fs::create_dir_all(&bin).unwrap();
        for (name, body) in
            [("claude", FAKE_AGENT), ("codex", DEAF_AGENT), ("claude-chat", CHAT_CLAUDE), ("codex-chat", CHAT_CODEX)]
        {
            use std::os::unix::fs::PermissionsExt;
            let p = bin.join(name);
            std::fs::write(&p, with_next_input(body)).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        // The login shell of the person, whose Claude Code keeps its files in a folder of the test.
        let shell = dir.join("sh");
        let body = format!(
            "#!/bin/sh\nexport CLAUDE_CONFIG_DIR='{}'\nexport CODEX_HOME='{}'\nexec /bin/sh \"$@\"\n",
            claude.display(),
            codex.display()
        );
        std::fs::write(&shell, body).unwrap();
        std::fs::set_permissions(&shell, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        // Set before any host thread starts; every test goes through here first.
        unsafe {
            std::env::set_var("RUNWICK_HOME", &home);
            std::env::set_var("RUNWICK_SOCKET", dir.join("h.sock"));
            std::env::set_var("SHELL", &shell);
        }
        Env { bin, claude, codex }
    })
}

/// What Claude Code saves when the person trusts a folder.
pub fn trust(dir: &std::path::Path) {
    static WRITING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let file = env().claude.join(".claude.json");
    let saved = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok());
    let mut config: serde_json::Value = saved.unwrap_or_else(|| serde_json::json!({ "projects": {} }));
    config["projects"][dir.to_string_lossy().as_ref()] = serde_json::json!({ "hasTrustDialogAccepted": true });
    let next = file.with_extension("next");
    std::fs::write(&next, config.to_string()).unwrap();
    std::fs::rename(next, file).unwrap();
}

pub fn fast() -> Timing {
    Timing {
        tick: Duration::from_millis(200),
        confirm_typed: Duration::from_millis(600),
        confirm_launch: Duration::from_millis(600),
        uncertain_typed: Duration::from_secs(3),
        uncertain_launch: Duration::from_secs(8),
        quiet_done: Duration::from_millis(1500),
        ready_quiet: Duration::from_millis(400),
        human_quiet: Duration::from_millis(500),
        interrupt_quiet: Duration::from_secs(5),
        typed_line_notice: Duration::from_secs(2),
        enter_delay: Duration::from_millis(100),
        answer_grace: Duration::from_millis(300),
    }
}

pub struct T {
    pub host: Arc<Host>,
    pub router: runwick_host::router::Router,
    pub ctx: Ctx,
    /// Frames sent to the test client (not inspected; kept so sends succeed).
    _frames: UnboundedReceiver<Frame>,
}

fn set_ask_first(host: &Host, on: bool) {
    let p = runwick_core::api::prefs::Prefs { ask_first: on, ..Default::default() };
    runwick_host::meta::kv_put(&host.store, "prefs", &serde_json::to_value(p).unwrap()).unwrap();
}

impl T {
    /// Whether the person is asked before an AI does something.
    pub fn ask_first(&self, on: bool) {
        set_ask_first(&self.host, on);
    }

    pub fn new() -> T {
        T::with_store(Store::open_in_memory().unwrap())
    }

    pub fn with_store(store: Store) -> T {
        T::with_timing(store, fast())
    }

    /// For a test that looks at one of the waits itself.
    pub fn with_timing(store: Store, timing: Timing) -> T {
        let e = env();
        let info = HostInfo {
            host_id: uuid::Uuid::now_v7(),
            device_name: "test".into(),
            version: "test".into(),
            os: "test".into(),
            arch: "test".into(),
            home: String::new(),
            started_at: runwick_core::now(),
            pid: std::process::id(),
            client_id: 0,
            build: String::new(),
        };
        let host = Host::new(info, store);
        let path = format!("{}:/usr/bin:/bin", e.bin.display());
        host.sessions.set_env_hook(Arc::new(move |_| EnvOverlay {
            version: 0,
            set: vec![("PATH".into(), path.clone())],
            unset: vec![],
        }));
        engine::install(&host, timing);
        runwick_host::sessions::boot(&host);
        runwick_host::collab::boot(&host);
        // The tests of the asking need it; [`T::ask_first`] turns it off.
        set_ask_first(&host, true);
        let (tx, frames) = tokio::sync::mpsc::unbounded_channel();
        let client = Arc::new(Client::new(host.next_client_id(), tx));
        // Requests here come from the window (and, for the agent side, methods agents may use too).
        client.interactive.store(true, std::sync::atomic::Ordering::Relaxed);
        T { ctx: Ctx { host: host.clone(), client }, host, router: runwick_host::router::build(), _frames: frames }
    }

    pub async fn call<M: Method>(&self, p: M::Params) -> Result<M::Output, RpcError> {
        let v = self.router.dispatch(self.ctx.clone(), M::NAME, serde_json::to_value(p).unwrap()).await?;
        Ok(serde_json::from_value(v).unwrap())
    }

    /// A new connection that proved nothing yet, known to the host like a connected client, and
    /// the frames it receives.
    pub fn connect(&self) -> (Arc<Client>, UnboundedReceiver<Frame>) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let client = Arc::new(Client::new(self.host.next_client_id(), tx));
        self.host.bus.add(client.clone());
        (client, rx)
    }

    /// A connected Runwick window.
    pub fn window(&self) -> (Arc<Client>, UnboundedReceiver<Frame>) {
        let (client, rx) = self.connect();
        client.interactive.store(true, std::sync::atomic::Ordering::Relaxed);
        (client, rx)
    }

    /// A call on a given connection.
    pub async fn call_on<M: Method>(&self, client: &Arc<Client>, p: M::Params) -> Result<M::Output, RpcError> {
        let ctx = Ctx { host: self.host.clone(), client: client.clone() };
        let v = self.router.dispatch(ctx, M::NAME, serde_json::to_value(p).unwrap()).await?;
        Ok(serde_json::from_value(v).unwrap())
    }

    /// A call from another connection: `Some(session)` proved that session (as the `runwick`
    /// command does with its run's token), `None` proved nothing (a raw client).
    pub async fn call_as<M: Method>(&self, session: Option<SessionId>, p: M::Params) -> Result<M::Output, RpcError> {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let client = Arc::new(Client::new(self.host.next_client_id(), tx));
        if let Some(s) = session {
            client.set_session(s);
        }
        self.call_on::<M>(&client, p).await
    }

    /// A call from a connection whose socket reported `peer_pid`, after it presented `token`.
    pub async fn call_from_pid<M: Method>(
        &self,
        peer_pid: u32,
        token: Option<&str>,
        p: M::Params,
    ) -> Result<M::Output, RpcError> {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let client = Arc::new(Client::new(self.host.next_client_id(), tx));
        client.set_peer_pid(peer_pid);
        if let Some(token) = token {
            self.call_on::<CollabIdentify>(&client, Identify { token: token.to_string() }).await?;
        }
        self.call_on::<M>(&client, p).await
    }

    /// The process of a session's run.
    pub fn pid_of(&self, session: SessionId) -> u32 {
        self.host.sessions.live(&self.host, session).and_then(|l| l.pid).expect("a running session")
    }

    /// A project on a fresh git repository with one commit; returns (workspace, folder). Claude
    /// Code was told to trust it.
    pub fn repo(&self) -> (uuid::Uuid, PathBuf) {
        let (ws, dir) = self.new_repo();
        trust(&dir);
        (ws, dir)
    }

    /// As [`T::repo`], but nobody has said yet that it can be trusted.
    pub fn new_repo(&self) -> (uuid::Uuid, PathBuf) {
        let d = scratch::dir();
        git(&d, &["init", "-q", "-b", "main"]);
        git(&d, &["config", "user.email", "t@example.com"]);
        git(&d, &["config", "user.name", "t"]);
        std::fs::write(d.join("a.txt"), "one\n").unwrap();
        git(&d, &["add", "."]);
        git(&d, &["commit", "-qm", "init"]);
        let opened = runwick_host::projects::open_folder(&self.host.store, &d.to_string_lossy()).unwrap();
        (opened.workspace.id, std::fs::canonicalize(&d).unwrap())
    }

    pub async fn parent(&self, ws: uuid::Uuid) -> SessionId {
        let p = StartSession {
            workspace_id: ws,
            tool: Tool::Shell,
            title: Some("대표".into()),
            initial_prompt: None,
            parent_id: None,
            role: None,
            cols: 100,
            rows: 30,
            chat: false,
        };
        runwick_host::sessions::start_session(self.host.clone(), p).await.unwrap().session.id
    }

    pub async fn until(&self, id: RequestId, what: &str, ok: impl Fn(&Request) -> bool) -> Request {
        for _ in 0..150 {
            let v = self.call::<CollabGet>(ById { id }).await.unwrap();
            if ok(&v.request) {
                return v.request;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let v = self.call::<CollabGet>(ById { id }).await.unwrap();
        panic!("timed out waiting for {what}: {:?} {:?}", v.request.status, v.request.reason);
    }
}

pub fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git").args(args).current_dir(dir).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}
