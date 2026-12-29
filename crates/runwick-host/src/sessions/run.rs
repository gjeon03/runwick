//! One run of a session: the process in its PTY and the threads that serve it.
//!
//! - reader: PTY output → host terminal model → attached clients (in that order, under the
//!   session lock, so an attach snapshot is never ahead of or behind the live stream)
//! - writer: client input and terminal replies → PTY
//! - waiter: process exit → record and live state
//! - (Codex) watcher: discovers the thread id for resume

use super::draft::{Attempts, Input};
use super::env::{self, EnvOverlay};
use super::rt::{Rt, RtState, focus_report};
use super::{codex, pty, record};
use crate::host::Host;
use runwick_core::api::sessions::{Phase, RunIdentity, Session, StartErrorKind, Tool};
use runwick_core::rpc::topic;
use runwick_core::wire::Frame;
use std::ffi::OsString;
use std::fs::File;
use std::io::{BufRead, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub struct Run {
    pub identity: RunIdentity,
    pub attempts: Attempts,
    pub pid: u32,
    pub(super) input: mpsc::Sender<Input>,
    pub master: OwnedFd,
    /// Its input and output are the messages of `chat`, not a terminal.
    pub chat: bool,
    /// Somebody ended it.
    pub stopped: bool,
}

/// What to start.
pub struct Launch<'a> {
    pub session: &'a Session,
    /// Resume the saved provider conversation instead of starting a new one.
    pub resume: bool,
    pub initial_prompt: Option<&'a str>,
    /// Run it as a chat ([`crate::chat::wanted`]).
    pub chat: bool,
    /// The person answers what the CLI wants to do ([`crate::prefs::ask_first`]).
    pub ask_first: bool,
}

pub type StartError = (StartErrorKind, String);

fn initial_input(launch: &Launch<'_>) -> bool {
    launch.session.tool.is_agent() && !launch.resume && launch.initial_prompt.is_some_and(|p| !p.trim().is_empty())
}

/// Start a run. Blocking (waits for the login environment and spawns a process).
pub fn start(host: &Arc<Host>, rt: &Arc<Rt>, launch: Launch<'_>, overlay: &EnvOverlay) -> Result<(), StartError> {
    let s = launch.session;
    let cwd = PathBuf::from(&s.cwd);
    if !cwd.is_dir() {
        return Err((StartErrorKind::FolderMissing, format!("작업 폴더를 찾을 수 없어요: {}", s.cwd)));
    }
    let login = env::login_env();
    let vars = env::session_env(&login, s.id, &s.cwd, overlay);
    let path = vars.iter().find(|(k, _)| k == "PATH").map(|(_, v)| v.as_str()).unwrap_or("");
    let guidance = host.sessions.guidance(host, s);
    let chat = launch.chat;
    if chat && crate::chat::trust::asks_first(&host.store, s) {
        return Err((StartErrorKind::SpawnFailed, crate::chat::trust::ASK_FIRST.into()));
    }
    let (program, mut args) = command(s, &launch, &login.shell(), path, guidance.as_deref(), &vars)?;
    if chat && s.tool == Tool::Claude && crate::assistant::is_assistant(&host.store, s) {
        let rules = crate::assistant::kept_rules(&cwd);
        if !rules.is_empty() {
            args.push("--allowedTools".into());
            args.extend(rules.into_iter().map(Into::into));
        }
    }
    let mut spec = pty::Spec { program, args, env: vars, cwd: cwd.clone(), piped: chat };

    let mut st = rt.lock();
    if st.run_active() || s.archived {
        return Err((StartErrorKind::SpawnFailed, "이 세션은 현재 새로 실행할 수 없어요".into()));
    }
    st.screen.restore().map_err(|e| (StartErrorKind::SpawnFailed, format!("마지막 화면을 읽지 못했어요: {e}")))?;
    st.launch_pending = true;
    let size = st.screen.size();
    drop(st);
    let token = super::Manager::new_token();
    spec.env.push((runwick_core::paths::ENV_SESSION_TOKEN.into(), token.clone()));
    let started = record::record_start(
        &host.store,
        s.id,
        &runwick_core::now(),
        overlay.version,
        s.provider_conv_id.as_deref(),
        host.instance_id,
        || {
            pty::spawn(&spec, size.cols, size.rows).map(|p| {
                let pid = p.child.id();
                (pty::Pending::new(p, &token), pid)
            })
        },
    );
    let mut st = rt.lock();
    st.launch_pending = false;
    let spawned = started
        .map_err(|e| {
            (
                StartErrorKind::SpawnFailed,
                format!("시작 기록을 저장하지 못해 {} 실행을 취소했어요. {}", s.tool.label(), e.message),
            )
        })?
        .map_err(|e| (StartErrorKind::SpawnFailed, format!("{} 실행에 실패했어요: {e}", s.tool.label())))?
        .confirmed();
    host.sessions.register_token(s.id, token);
    // A window may have resized during the transaction.
    let size = st.screen.size();
    if let Err(e) = pty::resize(&spawned.master, size.cols, size.rows) {
        tracing::debug!("cannot apply the latest size at launch: {e}");
    }
    st.run_seq += 1;
    let seq = st.run_seq;
    let (tx, rx) = mpsc::channel();
    let identity = RunIdentity { instance: host.instance_id, seq };
    st.last_run = Some(identity);
    let pid = spawned.child.id();
    // Capture the kernel start identity before the waiter is allowed to reap this pid.
    let codex_process =
        (!chat && s.tool == Tool::Codex && s.provider_conv_id.is_none()).then(|| pty::proc(pid)).flatten();
    st.run = Some(Run {
        identity,
        attempts: Default::default(),
        pid,
        input: tx,
        master: spawned.master,
        chat,
        stopped: false,
    });
    st.phase = Phase::Starting;
    st.ever_ran = true;
    st.exit_code = None;
    st.error = None;
    st.attention = None;
    st.typed_line = false;
    st.scanner = Default::default();
    st.input_prompt_since = None;
    st.has_input = initial_input(&launch);
    let old = st.chat.take();
    // Windows ask how a session runs also when it never was a chat.
    let reread = old.is_some() != chat || !chat && s.tool.is_agent();
    if chat {
        let mut next = crate::chat::Chat::begin(old, s, launch.resume, guidance, launch.ask_first);
        let mut first = next.greeting();
        if let Some(prompt) = launch.initial_prompt.filter(|_| initial_input(&launch)) {
            first.extend(next.say(prompt, &[], true));
        }
        st.chat = Some(next);
        if let Some(run) = &st.run {
            let _ = run.input.send(Input::Bytes(first));
        }
    }
    drop(st);
    if reread {
        crate::chat::again(host, s.id);
    }

    host.sessions.started(host, s, overlay);
    let (done_tx, done_rx) = mpsc::channel::<()>();
    spawn_thread("pty-read", {
        let (host, rt) = (host.clone(), rt.clone());
        move || read_loop(&host, &rt, seq, spawned.reader, done_tx)
    });
    let (said_tx, said_rx) = mpsc::channel::<()>();
    if let Some(output) = spawned.output {
        let (host, rt) = (host.clone(), rt.clone());
        spawn_thread("chat-read", move || chat_loop(&host, &rt, seq, output, said_tx));
    } else {
        drop(said_tx);
    }
    spawn_thread("pty-write", {
        let rt = rt.clone();
        move || write_loop(&rt, rx, spawned.writer)
    });
    spawn_thread("pty-wait", {
        let (host, rt) = (host.clone(), rt.clone());
        let mut child = spawned.child;
        move || {
            let status = child.wait();
            // Let the reader drain what the program wrote last.
            let _ = done_rx.recv_timeout(Duration::from_millis(500));
            let _ = said_rx.recv_timeout(Duration::from_millis(500));
            let code = status.ok().map(|s| s.code().unwrap_or_else(|| 128 + s.signal().unwrap_or(0)));
            finish(&host, &rt, seq, code);
        }
    });
    if let Some(leader) = codex_process {
        let root = codex::sessions_dir(&spec.env, &cwd);
        let writer = codex::Writer::new(leader, &spec.program, &spec.args);
        spawn_thread("codex-thread-id", {
            let (host, rt) = (host.clone(), rt.clone());
            move || watch_codex_thread(&host, &rt, identity, writer, &root, &cwd)
        });
    }
    host.sessions.wake();
    tracing::info!(session = %s.id, tool = ?s.tool, pid, "run started");
    Ok(())
}

fn spawn_thread(name: &str, f: impl FnOnce() + Send + 'static) {
    if let Err(e) = std::thread::Builder::new().name(format!("runwick-{name}")).spawn(f) {
        tracing::error!("cannot start {name} thread: {e}");
    }
}

/// Program and arguments for a tool; CLIs are resolved on the run's `PATH`. `guidance` is
/// given to Claude Code as `--append-system-prompt` (2.1.319) and Codex as
/// `developer_instructions` (0.167.0). Codex runs without the shared daemon so its tools keep
/// this run's process ancestry and lifetime. Only public Runwick variables enter its config;
/// the session token must stay out of argv, and known peers are identified by ancestry.
fn command(
    s: &Session,
    launch: &Launch<'_>,
    shell: &str,
    path: &str,
    guidance: Option<&str>,
    vars: &[(String, String)],
) -> Result<(PathBuf, Vec<OsString>), StartError> {
    let mut args: Vec<OsString> = Vec::new();
    let chat = launch.chat;
    let program = match s.tool {
        Tool::Shell => {
            args.push("-l".into());
            PathBuf::from(shell)
        }
        Tool::Claude | Tool::Codex => {
            let name = if s.tool == Tool::Claude { "claude" } else { "codex" };
            let Some(path) = crate::tools::resolve(name, path) else {
                return Err((
                    StartErrorKind::NotInstalled,
                    format!("{} CLI(`{name}`)를 찾지 못했어요. 설치한 뒤 다시 시도해 주세요.", s.tool.label()),
                ));
            };
            let guidance = guidance.filter(|g| !g.trim().is_empty());
            if s.tool == Tool::Codex {
                // Global options precede `resume <id>` as well as a fresh prompt.
                args.push("--no-daemon".into());
                for (key, value) in vars {
                    if matches!(key.as_str(), "RUNWICK_HOME" | "RUNWICK_SOCKET" | "RUNWICK_SESSION_ID") {
                        codex_config(&mut args, &format!("shell_environment_policy.set.{key}"), value);
                    }
                }
                if let Some(g) = guidance.filter(|_| !chat) {
                    codex_config(&mut args, "developer_instructions", g);
                }
            }
            if !launch.ask_first {
                args.extend(crate::chat::allow_all(s.tool).iter().map(Into::into));
            }
            if chat {
                args.extend(crate::chat::args(s.tool).iter().map(Into::into));
            }
            let conv = s.provider_conv_id.as_deref();
            match (s.tool, launch.resume, conv) {
                (_, true, None) => {
                    return Err((
                        StartErrorKind::NotResumable,
                        "저장된 대화 ID가 없어 같은 대화를 재개할 수 없어요".into(),
                    ));
                }
                (Tool::Claude, true, Some(id)) => args.extend(["--resume".into(), id.into()]),
                (Tool::Claude, false, Some(id)) => args.extend(["--session-id".into(), id.into()]),
                // Asked for in a message, like a new one.
                (Tool::Codex, ..) if chat => {}
                (Tool::Codex, true, Some(id)) => args.extend(["resume".into(), id.into()]),
                _ => {}
            }
            if s.tool == Tool::Claude
                && let Some(g) = guidance
            {
                args.extend(["--append-system-prompt".into(), g.into()]);
            }
            if !chat
                && !launch.resume
                && let Some(p) = launch.initial_prompt.filter(|p| !p.trim().is_empty())
            {
                // The prompt can come from another agent (delegation). End option parsing first so a
                // prompt such as "--flag ..." is always read as text, never as a CLI option.
                // Both CLIs' parsers honour `--` (checked with Claude Code 2.1.319 and codex-cli
                // 0.164.0: a prompt "--version …" arrives as the first message, not as the option).
                args.push("--".into());
                args.push(p.into());
            }
            path
        }
    };
    if s.tool == Tool::Shell && !Path::new(&program).is_file() {
        return Err((StartErrorKind::NotInstalled, format!("셸을 찾지 못했어요: {}", program.display())));
    }
    Ok((program, args))
}

fn codex_config(args: &mut Vec<OsString>, key: &str, value: &str) {
    // JSON escaping plus DEL escaping produces a TOML basic string. Pass one argv entry,
    // never shell text, so quotes and newlines cannot add options or config keys.
    let value = serde_json::to_string(value).expect("a string serializes").replace('\u{7f}', "\\u007f");
    args.extend(["-c".into(), format!("{key}={value}").into()]);
}

fn read_loop(host: &Arc<Host>, rt: &Arc<Rt>, seq: u64, mut reader: File, done: mpsc::Sender<()>) {
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break, // EIO once the last process holding the terminal is gone
        };
        let data = &buf[..n];
        {
            let mut st = rt.lock();
            if st.run_seq != seq {
                continue; // a previous run's straggler; its terminal state was reset
            }
            on_output(rt, &mut st, data);
        }
        host.sessions.wake();
    }
    {
        let mut st = rt.lock();
        if st.run_seq == seq {
            st.drained_run = seq;
            st.release_screen();
        }
    }
    let _ = done.send(());
}

/// Output of a chat: one message per line.
fn chat_loop(host: &Arc<Host>, rt: &Arc<Rt>, seq: u64, output: File, said: mpsc::Sender<()>) {
    let mut reader = std::io::BufReader::with_capacity(64 * 1024, output);
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let after = {
            let mut st = rt.lock();
            if st.run_seq != seq {
                continue;
            }
            on_message(&mut st, &line)
        };
        // Never with the session locked: the store is taken before it elsewhere.
        if let Some(thread) = after {
            crate::chat::keep_thread(host, rt.id, thread);
        }
        host.sessions.wake();
    }
    let _ = said.send(());
}

/// A message of the CLI. Returns the id of a new conversation.
fn on_message(st: &mut RtState, line: &[u8]) -> Option<uuid::Uuid> {
    let chat = st.chat.as_mut()?;
    let after = chat.line(line);
    let (ready, asks) = (chat.ready(), chat.attention());
    if let Some(run) = &st.run
        && !after.send.is_empty()
    {
        let _ = run.input.send(Input::Bytes(after.send));
    }
    if ready && st.phase == Phase::Starting {
        st.phase = Phase::Running;
    }
    st.attention = asks;
    let idle = st.chatting().is_some_and(|c| c.idle());
    st.set_input_prompt(idle, Instant::now());
    st.last_output = Some(Instant::now());
    st.last_output_at = Some(runwick_core::now());
    st.unread |= after.ended;
    after.thread
}

fn on_output(rt: &Rt, st: &mut RtState, data: &[u8]) {
    if st.chatting().is_some() {
        // Only its error output is in the terminal, for which a chat has no screen.
        if let Some(chat) = &mut st.chat {
            chat.hear(data);
        }
        return;
    }
    let fx = st.screen.model_mut().advance(data);
    let content = st.scanner.scan(data);
    if !fx.forward.is_empty() {
        st.screen.changed();
    }
    // Clients get what passed the output guard, the same bytes the host's terminal saw.
    st.attached.retain(|a| Frame::output_chunks(rt.id, &fx.forward).all(|f| a.client.send(f)));
    if !fx.reply.is_empty()
        && let Some(run) = &st.run
    {
        let _ = run.input.send(Input::Bytes(fx.reply));
    }
    // Agent CLIs retitle the window constantly; their session title comes from the person or
    // the first user message (records), never from the program. See `live::shell_title`.
    if let Some(title) = fx.title
        && !rt.tool.is_agent()
    {
        st.pending_title = Some((title, Instant::now()));
    }
    if fx.bell && st.has_input && !st.anyone_viewing() {
        st.bell_at = Some(runwick_core::now());
    }
    if content {
        st.last_output = Some(Instant::now());
        st.last_output_at = Some(runwick_core::now());
        st.screen_dirty = true;
        if st.has_input && !st.anyone_viewing() {
            st.unread = true;
        }
        if st.phase == Phase::Starting {
            st.phase = Phase::Running;
        }
    }
}

fn write_loop(rt: &Rt, rx: mpsc::Receiver<Input>, mut writer: impl Write) {
    for input in rx {
        match input {
            Input::Bytes(data) if writer.write_all(&data).is_err() => break,
            Input::Bytes(_) => {}
            Input::End => break,
            Input::Window { client, run, data } => {
                if write_window(rt, &mut writer, client, run, &data).is_err() {
                    break;
                }
            }
            Input::Draft(draft) => draft.write(rt, &mut writer),
        }
    }
}

/// Each writer owns one run's PTY for its entire lifetime. Recheck ownership and run together
/// before every partial write, releasing the lock so a blocked PTY cannot block stop or takeover.
fn write_window(
    rt: &Rt,
    writer: &mut impl Write,
    client: crate::host::ClientId,
    run: RunIdentity,
    data: &[u8],
) -> std::io::Result<()> {
    let mut remaining = data;
    while !remaining.is_empty() {
        {
            let mut st = rt.lock();
            if st.owner != Some(client)
                || st.run.as_ref().is_none_or(|r| r.identity != run)
                || !st
                    .attachment(client)
                    .is_some_and(|a| a.client.is_interactive() && a.interactive && a.input_run == Some(run))
            {
                return Ok(());
            }
            // Before the write: the answer can be here before the write returns. That a window
            // looks at it asks the program nothing.
            st.has_input |= !focus_report(data);
        }
        let n = match writer.write(remaining) {
            Ok(0) => return Err(std::io::ErrorKind::WriteZero.into()),
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        remaining = &remaining[n..];
    }
    Ok(())
}

fn finish(host: &Arc<Host>, rt: &Arc<Rt>, seq: u64, code: Option<i32>) {
    let screen = {
        let mut st = rt.lock();
        if st.run.as_ref().is_none_or(|run| run.identity.seq != seq) {
            return;
        }
        let stopped = st.run.take().is_some_and(|run| run.stopped);
        if let Some(chat) = &mut st.chat {
            chat.end(rt.tool, code, stopped);
        }
        // What stood in its input line went with it.
        st.typed_line = false;
        host.sessions.revoke_token(rt.id);
        let snapshot = st.screen.snapshot_if_changed();
        st.release_screen();
        snapshot
    };
    if let Some(screen) = screen {
        screen.persist(rt);
    }
    // Recorded before it is announced: whoever sees the run as ended also finds the record
    // ended (never a stopped run still marked as interrupted).
    let ended_at = runwick_core::now();
    let mut delay = Duration::from_millis(250);
    while let Err(e) = record::mark_ended(&host.store, rt.id, host.instance_id, &ended_at, code) {
        {
            let mut st = rt.lock();
            if st.end_record_error.is_none() {
                tracing::warn!(session = %rt.id, "record end failed: {e}");
                st.phase = Phase::Exited;
                st.exit_code = code;
                st.end_record_error =
                    Some("프로세스가 종료됐어요. 종료 기록을 저장하지 못해 다시 시도하고 있어요".into());
                host.sessions.wake();
                host.bus.changed(&[topic::SESSIONS]);
            }
        }
        std::thread::sleep(delay);
        delay = (delay * 2).min(Duration::from_secs(5));
    }
    crate::assistant::run_ended(host, rt.id);
    if rt.tool != Tool::Shell {
        crate::records::run_ended(host, rt.id);
    }
    {
        let mut st = rt.lock();
        if st.run_seq == seq {
            st.end_record_error = None;
            st.phase = Phase::Exited;
            st.exit_code = code;
            st.attention = None;
        }
    }
    tracing::info!(session = %rt.id, ?code, "run ended");
    host.bus.changed(&[topic::SESSIONS]);
    host.sessions.wake();
}

pub fn is_running(rt: &Rt) -> bool {
    rt.lock().run.is_some()
}

fn watch_codex_thread(host: &Host, rt: &Rt, run: RunIdentity, mut observer: codex::Writer, root: &Path, cwd: &Path) {
    let begun = Instant::now();
    loop {
        if !current_codex_run(&rt.lock(), run, observer.leader.pid) || !pty::alive(&observer.leader) {
            return;
        }
        if let Some((writer, thread)) = observer.thread(root, cwd) {
            // File inspection and waiting for the DB are outside the terminal lock. Only a
            // matching, still-live generation may perform the one compare-and-set.
            let claimed = host.store.with(|c| claim_codex_thread(c, rt, run, observer.leader, writer, thread));
            match claimed {
                Ok(changed) => {
                    if changed {
                        host.bus.changed(&[topic::SESSIONS]);
                    }
                    return;
                }
                Err(error) => tracing::warn!(%error, session = %rt.id, "could not save Codex thread id"),
            }
        }
        std::thread::sleep(codex::next_poll(begun.elapsed()));
    }
}

fn current_codex_run(st: &RtState, expected: RunIdentity, pid: u32) -> bool {
    st.run.as_ref().is_some_and(|r| r.identity == expected && r.pid == pid)
}

fn claim_codex_thread(
    c: &rusqlite::Connection,
    rt: &Rt,
    run: RunIdentity,
    leader: pty::Proc,
    writer: pty::Proc,
    thread: uuid::Uuid,
) -> rusqlite::Result<bool> {
    let st = rt.lock();
    if !current_codex_run(&st, run, leader.pid)
        || !pty::alive(&leader)
        || (writer != leader && (!pty::alive(&writer) || crate::collab::parent_pid(writer.pid) != Some(leader.pid)))
    {
        return Ok(false);
    }
    record::claim_conv_id(c, rt.id, thread)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_output_and_bells_are_not_unread() {
        for tool in [Tool::Shell, Tool::Claude, Tool::Codex] {
            let rt = Rt::new(uuid::Uuid::new_v4(), tool, super::super::term::Size::clamped(80, 24));
            let mut st = rt.lock();
            st.phase = Phase::Starting;
            on_output(&rt, &mut st, b"Welcome\r\n> \x07");
            assert!(!st.unread, "{tool:?} startup output is not a response");
            assert!(st.bell_at.is_none(), "a startup bell is not a response");
            assert!(st.last_output.is_some(), "startup still updates activity and the screen");
            assert_eq!(st.phase, Phase::Running);
        }
    }

    fn input_channel(st: &mut RtState) -> mpsc::Receiver<Input> {
        let (tx, rx) = mpsc::channel();
        st.run = Some(Run {
            identity: RunIdentity { instance: uuid::Uuid::nil(), seq: 1 },
            attempts: Default::default(),
            pid: 0,
            input: tx,
            master: File::open("/dev/null").unwrap().into(),
            chat: false,
            stopped: false,
        });
        rx
    }

    #[tokio::test]
    async fn window_input_checks_the_applied_run_at_enqueue_and_again_at_the_pty() {
        use super::super::{attach, on_input, on_run_input};
        use runwick_core::api::sessions::Attach;
        use std::sync::atomic::Ordering;
        let (mut ctx, _, id, rt) = super::super::archive_tests::fixture();
        let (tx, _frames) = tokio::sync::mpsc::unbounded_channel();
        ctx.client = Arc::new(crate::host::Client::new(1, tx));
        ctx.client.interactive.store(true, Ordering::Relaxed);
        let params = Attach { id, cols: 80, rows: 24, interactive: true };
        let first_rx = input_channel(&mut rt.lock());
        let first = attach(ctx.clone(), params.clone(), true).await.unwrap().run.unwrap();
        on_run_input(&ctx.host, &ctx.client, id, first, b"queued before stop".to_vec());
        rt.lock().run.take();
        let second_rx = input_channel(&mut rt.lock());
        let second = RunIdentity { instance: first.instance, seq: first.seq + 1 };
        rt.lock().run.as_mut().unwrap().identity = second;
        let mut bytes = Vec::new();
        write_loop(&rt, first_rx, &mut bytes);
        assert!(bytes.is_empty(), "a dequeued frame cannot write after replacement");
        on_run_input(&ctx.host, &ctx.client, id, first, b"delayed old screen".to_vec());
        on_run_input(&ctx.host, &ctx.client, id, second, b"new screen not yet attached".to_vec());
        assert!(second_rx.try_recv().is_err());
        assert_eq!(attach(ctx.clone(), params.clone(), true).await.unwrap().run, Some(second));
        on_run_input(&ctx.host, &ctx.client, id, first, b"old frame after fresh attach".to_vec());
        on_run_input(
            &ctx.host,
            &ctx.client,
            id,
            RunIdentity { instance: uuid::Uuid::new_v4(), seq: second.seq },
            b"other host".to_vec(),
        );
        assert!(!on_input(&ctx.host, &ctx.client, id, b"untagged on observed attachment".to_vec()));
        assert!(second_rx.try_recv().is_err());

        on_run_input(&ctx.host, &ctx.client, id, second, b"before takeover".to_vec());
        rt.lock().owner = Some(2);
        let Input::Window { client, run, data } = second_rx.try_recv().unwrap() else { panic!() };
        write_window(&rt, &mut bytes, client, run, &data).unwrap();
        assert!(bytes.is_empty(), "a different owner took input while the frame was queued");
        rt.lock().owner = Some(ctx.client.id);
        on_run_input(&ctx.host, &ctx.client, id, second, b"current".to_vec());
        let Input::Window { client, run, data } = second_rx.try_recv().unwrap() else { panic!() };
        write_window(&rt, &mut bytes, client, run, &data).unwrap();
        assert_eq!(bytes, b"current");

        // The legacy attachment remains tied to the first observed process across reattach.
        attach(ctx.clone(), params.clone(), false).await.unwrap();
        assert!(!on_input(&ctx.host, &ctx.client, id, vec![3]));
        assert!(second_rx.try_recv().is_ok());
        rt.lock().run.as_mut().unwrap().identity.seq += 1;
        super::super::detach(&rt, ctx.client.id);
        attach(ctx.clone(), params, false).await.unwrap();
        assert!(on_input(&ctx.host, &ctx.client, id, vec![3]), "legacy peers reconnect for a fresh screen");
        assert!(second_rx.try_recv().is_err());
    }

    #[test]
    fn a_late_waiter_keeps_the_replacement_pid_token_and_start_record() {
        let (ctx, _, id, rt) = super::super::archive_tests::fixture();
        let seq = 2;
        {
            let mut st = rt.lock();
            let _rx = input_channel(&mut st);
            st.run.as_mut().unwrap().identity.seq = seq;
            st.run_seq = seq;
            st.phase = Phase::Running;
        }
        let token = ctx.host.sessions.issue_token(id);
        record::record_start(&ctx.host.store, id, &runwick_core::now(), 0, None, ctx.host.instance_id, || {
            Ok::<_, ()>(((), 0))
        })
        .unwrap()
        .unwrap();
        finish(&ctx.host, &rt, seq - 1, Some(77));
        let current = record::get(&ctx.host.store, id).unwrap();
        assert!(current.was_running && current.session.ended_at.is_none() && current.session.exit_code.is_none());
        assert_eq!(rt.lock().run.as_ref().unwrap().identity.seq, seq);
        assert_eq!(rt.lock().phase, Phase::Running);
        assert_eq!(ctx.host.sessions.session_for_token(&token), Some(id));
    }

    #[test]
    fn output_after_input_is_unread_only_when_not_viewed() {
        for tool in [Tool::Shell, Tool::Claude, Tool::Codex] {
            let rt = Rt::new(uuid::Uuid::new_v4(), tool, super::super::term::Size::clamped(80, 24));
            let mut st = rt.lock();
            let rx = input_channel(&mut st);
            assert!(st.send_input(b"task\r".to_vec()));
            assert!(matches!(rx.try_recv(), Ok(Input::Bytes(b)) if b == b"task\r"));
            on_output(&rt, &mut st, b"answer\x07");
            assert!(st.unread);
            assert!(st.bell_at.is_some());

            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            st.attached.push(super::super::rt::Attachment {
                client: Arc::new(crate::host::Client::new(1, tx)),
                interactive: true,
                input_run: None,
                observed: false,
                viewing: true,
            });
            st.unread = false;
            st.bell_at = None;
            on_output(&rt, &mut st, b"visible answer\x07");
            assert!(!st.unread);
            assert!(st.bell_at.is_none());
        }
    }

    /// A program that answers before the write returns.
    struct Quick<'a>(&'a Rt);

    impl Write for Quick<'_> {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            on_output(self.0, &mut self.0.lock(), b"done\r\n");
            Ok(data.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn an_answer_faster_than_the_write_is_unread() {
        use super::super::{attach, on_run_input};
        use runwick_core::api::sessions::Attach;
        let (mut ctx, _, id, rt) = super::super::archive_tests::fixture();
        let (tx, _frames) = tokio::sync::mpsc::unbounded_channel();
        ctx.client = Arc::new(crate::host::Client::new(1, tx));
        ctx.client.interactive.store(true, std::sync::atomic::Ordering::Relaxed);
        let rx = input_channel(&mut rt.lock());
        let params = Attach { id, cols: 80, rows: 24, interactive: true };
        let run = attach(ctx.clone(), params, true).await.unwrap().run.unwrap();
        on_run_input(&ctx.host, &ctx.client, id, run, b"task\r".to_vec());
        let Input::Window { client, run, data } = rx.try_recv().unwrap() else { panic!() };
        write_window(&rt, &mut Quick(&rt), client, run, &data).unwrap();
        assert!(rt.lock().unread);
    }

    #[test]
    fn terminal_replies_and_failed_sends_do_not_count_as_input() {
        let rt = Rt::new(uuid::Uuid::new_v4(), Tool::Shell, super::super::term::Size::clamped(80, 24));
        let mut st = rt.lock();
        assert!(!st.send_input(b"no run".to_vec()));
        let rx = input_channel(&mut st);
        assert!(!st.send_input(Vec::new()));
        on_output(&rt, &mut st, b"\x1b[6n");
        assert!(matches!(rx.try_recv(), Ok(Input::Bytes(b)) if !b.is_empty()), "the host replies to terminal queries");
        on_output(&rt, &mut st, b"prompt\x07");
        assert!(!st.has_input);
        assert!(!st.unread);
        assert!(st.bell_at.is_none());
        drop(rx);
        assert!(!st.send_input(b"disconnected".to_vec()));
        assert!(!st.has_input);
    }

    #[test]
    fn a_cli_nobody_asked_anything_is_not_busy_once_its_prompt_stands() {
        use super::super::rt::BUSY_WINDOW;
        let rt = Rt::new(uuid::Uuid::new_v4(), Tool::Claude, super::super::term::Size::clamped(80, 24));
        let mut st = rt.lock();
        let _rx = input_channel(&mut st);
        let now = Instant::now();
        (st.last_output, st.input_prompt_since) = (Some(now), None);
        assert!(st.busy(now), "still starting");
        st.input_prompt_since = Some(now);
        assert!(st.busy(now), "the prompt was drawn just now");
        st.input_prompt_since = now.checked_sub(BUSY_WINDOW);
        assert!(!st.busy(now), "only its start screen moves");
        assert!(st.send_input(b"task\r".to_vec()));
        assert!(st.busy(now), "asked: output is work");
    }

    #[test]
    fn only_delivered_launch_prompts_enable_unread_output() {
        for tool in [Tool::Shell, Tool::Claude, Tool::Codex] {
            let s = session(tool, None);
            for prompt in [None, Some(""), Some(" \n"), Some("review this")] {
                for resume in [false, true] {
                    let launch = Launch { session: &s, resume, initial_prompt: prompt, chat: false, ask_first: true };
                    let rt = Rt::new(s.id, tool, super::super::term::Size::clamped(80, 24));
                    let mut st = rt.lock();
                    st.has_input = initial_input(&launch);
                    on_output(&rt, &mut st, b"output");
                    assert_eq!(st.unread, tool.is_agent() && !resume && prompt == Some("review this"));
                }
            }
        }
    }

    pub(super) fn session(tool: Tool, conv: Option<&str>) -> Session {
        Session {
            id: uuid::Uuid::new_v4(),
            project_id: uuid::Uuid::new_v4(),
            workspace_id: uuid::Uuid::new_v4(),
            title: "t".into(),
            title_user_set: false,
            tool,
            provider_conv_id: conv.map(str::to_string),
            parent_id: None,
            source_session_id: None,
            role: None,
            cwd: "/".into(),
            created_at: runwick_core::now(),
            last_active_at: None,
            ended_at: None,
            exit_code: None,
            hidden: false,
            archived: false,
            env_version: 0,
            interrupted: false,
            continues: false,
            origin_device: None,
        }
    }

    fn fake_bin(dir: &Path, name: &str) {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.join(name);
        std::fs::write(&p, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn args(r: Result<(PathBuf, Vec<OsString>), StartError>) -> Vec<String> {
        r.unwrap().1.into_iter().map(|a| a.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn only_shells_take_titles_from_the_program() {
        let osc = b"\x1b]2;\xe2\x9c\xb3 Fix login bug\x07";
        for tool in Tool::ALL {
            let rt = Rt::new(uuid::Uuid::new_v4(), tool, super::super::term::Size::clamped(80, 24));
            let mut st = rt.lock();
            on_output(&rt, &mut st, osc);
            assert_eq!(st.pending_title.is_some(), !tool.is_agent(), "{tool:?}");
        }
    }

    #[test]
    fn a_chat_is_started_in_the_mode_that_talks_in_messages() {
        let d = tempfile::tempdir().unwrap();
        fake_bin(d.path(), "claude");
        fake_bin(d.path(), "codex");
        let path = d.path().to_string_lossy().into_owned();
        let g = Some("guide");
        let mut c = session(Tool::Claude, Some("uuid-1"));
        c.cwd = path.clone();
        for (resume, how) in [(false, "--session-id"), (true, "--resume")] {
            let launch =
                Launch { session: &c, resume, initial_prompt: Some("sent as a message"), chat: true, ask_first: true };
            let mut want: Vec<&str> = crate::chat::args(Tool::Claude).to_vec();
            want.extend([how, "uuid-1", "--append-system-prompt", "guide"]);
            assert_eq!(args(command(&c, &launch, "/bin/sh", &path, g, &[])), want);
        }
        let x = session(Tool::Codex, Some("thread-9"));
        let launch = Launch { session: &x, resume: true, initial_prompt: None, chat: true, ask_first: true };
        assert_eq!(args(command(&x, &launch, "/bin/sh", &path, g, &[])), ["--no-daemon", "app-server"]);
    }

    #[test]
    fn a_cli_that_may_do_everything_is_told_so_before_its_command() {
        let d = tempfile::tempdir().unwrap();
        fake_bin(d.path(), "claude");
        fake_bin(d.path(), "codex");
        let path = d.path().to_string_lossy().into_owned();
        let codex = ["--no-daemon", "-c", "approval_policy=\"never\"", "-c", "sandbox_mode=\"danger-full-access\""];
        for chat in [false, true] {
            let c = session(Tool::Claude, Some("uuid-1"));
            let launch = Launch { session: &c, resume: true, initial_prompt: None, chat, ask_first: false };
            let got = args(command(&c, &launch, "/bin/sh", &path, None, &[]));
            assert_eq!(got[..2], ["--permission-mode", "bypassPermissions"]);
            let x = session(Tool::Codex, Some("thread-9"));
            let launch = Launch { session: &x, resume: true, initial_prompt: None, chat, ask_first: false };
            let got = args(command(&x, &launch, "/bin/sh", &path, None, &[]));
            assert_eq!(got[..5], codex);
            assert_eq!(got[5], if chat { "app-server" } else { "resume" });
        }
        let sh = session(Tool::Shell, None);
        let launch = Launch { session: &sh, resume: false, initial_prompt: None, chat: false, ask_first: false };
        assert_eq!(args(command(&sh, &launch, "/bin/sh", "", None, &[])), ["-l"]);
    }

    #[test]
    fn missing_cli_is_reported_as_not_installed() {
        let s = session(Tool::Claude, Some("abc"));
        let launch = Launch { session: &s, resume: false, initial_prompt: None, chat: false, ask_first: true };
        let err = command(&s, &launch, "/bin/sh", "/nonexistent", None, &[]).unwrap_err();
        assert_eq!(err.0, StartErrorKind::NotInstalled);
        assert!(err.1.contains("claude"), "{}", err.1);
    }

    #[test]
    fn agent_arguments_for_new_resume_and_prompt() {
        let d = tempfile::tempdir().unwrap();
        fake_bin(d.path(), "claude");
        fake_bin(d.path(), "codex");
        let path = d.path().to_string_lossy().into_owned();
        let c = session(Tool::Claude, Some("uuid-1"));
        let new =
            Launch { session: &c, resume: false, initial_prompt: Some("고쳐줘"), chat: false, ask_first: true };
        assert_eq!(args(command(&c, &new, "/bin/sh", &path, None, &[])), ["--session-id", "uuid-1", "--", "고쳐줘"]);
        // A flag-shaped prompt stays a positional argument after the end-of-options marker.
        let flaggy = Launch {
            session: &c,
            resume: false,
            initial_prompt: Some("--dangerous-flag do it"),
            chat: false,
            ask_first: true,
        };
        assert_eq!(
            args(command(&c, &flaggy, "/bin/sh", &path, None, &[])),
            ["--session-id", "uuid-1", "--", "--dangerous-flag do it"]
        );
        let resume =
            Launch { session: &c, resume: true, initial_prompt: Some("ignored"), chat: false, ask_first: true };
        assert_eq!(args(command(&c, &resume, "/bin/sh", &path, None, &[])), ["--resume", "uuid-1"]);
        let x = session(Tool::Codex, None);
        let new = Launch { session: &x, resume: false, initial_prompt: None, chat: false, ask_first: true };
        assert_eq!(args(command(&x, &new, "/bin/sh", &path, None, &[])), ["--no-daemon"]);
        let flaggy = Launch {
            session: &x,
            resume: false,
            initial_prompt: Some("-c sandbox=none 정리"),
            chat: false,
            ask_first: true,
        };
        assert_eq!(
            args(command(&x, &flaggy, "/bin/sh", &path, None, &[])),
            ["--no-daemon", "--", "-c sandbox=none 정리"]
        );
        let resume = Launch { session: &x, resume: true, initial_prompt: None, chat: false, ask_first: true };
        assert_eq!(command(&x, &resume, "/bin/sh", &path, None, &[]).unwrap_err().0, StartErrorKind::NotResumable);
        let x = session(Tool::Codex, Some("thread-9"));
        let resume = Launch { session: &x, resume: true, initial_prompt: None, chat: false, ask_first: true };
        assert_eq!(args(command(&x, &resume, "/bin/sh", &path, None, &[])), ["--no-daemon", "resume", "thread-9"]);
        let sh = session(Tool::Shell, None);
        let new = Launch { session: &sh, resume: false, initial_prompt: None, chat: false, ask_first: true };
        assert_eq!(args(command(&sh, &new, "/bin/sh", "", None, &[])), ["-l"]);
    }

    #[test]
    fn handoff_is_one_prompt_argument_with_normal_launch_options() {
        let d = tempfile::tempdir().unwrap();
        fake_bin(d.path(), "claude");
        fake_bin(d.path(), "codex");
        for tool in [Tool::Claude, Tool::Codex] {
            let s = session(tool, (tool == Tool::Claude).then_some("new-id"));
            let prompt = super::super::handoff::text(&s, &[], &[]);
            let launch =
                Launch { session: &s, resume: false, initial_prompt: Some(&prompt), chat: false, ask_first: true };
            let (program, argv) =
                command(&s, &launch, "/bin/sh", d.path().to_str().unwrap(), Some("guidance"), &[]).unwrap();
            assert_eq!(program, d.path().join(if tool == Tool::Claude { "claude" } else { "codex" }));
            assert_eq!(argv.last(), Some(&OsString::from(&prompt)));
            assert_eq!(argv[argv.len() - 2], "--");
            assert_eq!(argv.iter().filter(|a| **a == OsString::from(&prompt)).count(), 1);
            assert!(!argv.contains(&OsString::from("resume")));
            assert!(!argv.contains(&OsString::from("--resume")));
            assert!(initial_input(&launch));
        }
    }

    #[test]
    fn guidance_goes_before_the_prompt_marker() {
        let d = tempfile::tempdir().unwrap();
        fake_bin(d.path(), "claude");
        fake_bin(d.path(), "codex");
        let path = d.path().to_string_lossy().into_owned();
        let g = Some("Use \"runwick\".\nLine 2");
        let c = session(Tool::Claude, Some("uuid-1"));
        let new =
            Launch { session: &c, resume: false, initial_prompt: Some("고쳐줘"), chat: false, ask_first: true };
        assert_eq!(
            args(command(&c, &new, "/bin/sh", &path, g, &[])),
            ["--session-id", "uuid-1", "--append-system-prompt", "Use \"runwick\".\nLine 2", "--", "고쳐줘"]
        );
        let resume = Launch { session: &c, resume: true, initial_prompt: None, chat: false, ask_first: true };
        assert_eq!(
            args(command(&c, &resume, "/bin/sh", &path, g, &[])),
            ["--resume", "uuid-1", "--append-system-prompt", "Use \"runwick\".\nLine 2"]
        );
        let x = session(Tool::Codex, Some("thread-9"));
        let resume = Launch { session: &x, resume: true, initial_prompt: None, chat: false, ask_first: true };
        assert_eq!(
            args(command(&x, &resume, "/bin/sh", &path, g, &[])),
            ["--no-daemon", "-c", "developer_instructions=\"Use \\\"runwick\\\".\\nLine 2\"", "resume", "thread-9"]
        );
        let x = session(Tool::Codex, None);
        let new = Launch { session: &x, resume: false, initial_prompt: Some("검토"), chat: false, ask_first: true };
        assert_eq!(
            args(command(&x, &new, "/bin/sh", &path, g, &[])),
            ["--no-daemon", "-c", "developer_instructions=\"Use \\\"runwick\\\".\\nLine 2\"", "--", "검토"]
        );
        let sh = session(Tool::Shell, None);
        let new = Launch { session: &sh, resume: false, initial_prompt: None, chat: false, ask_first: true };
        assert_eq!(args(command(&sh, &new, "/bin/sh", "", g, &[])), ["-l"]);
    }

    #[test]
    fn codex_sets_only_public_routing_variables_even_without_guidance() {
        let d = tempfile::tempdir().unwrap();
        fake_bin(d.path(), "codex");
        let path = d.path().to_string_lossy().into_owned();
        let home = "/tmp/한글 \"home\"\\path\nnext\u{7f}";
        let vars: Vec<(String, String)> = [
            ("RUNWICK_HOME", home),
            ("RUNWICK_SOCKET", "/tmp/runwick.sock"),
            ("RUNWICK_SESSION_ID", "session-id"),
            ("RUNWICK_SESSION_TOKEN", "must-not-appear"),
            ("UNRELATED_KEY", "also-private"),
            ("PATH", "/preserve/the/users/path"),
        ]
        .into_iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect();
        for resume in [false, true] {
            let s = session(Tool::Codex, resume.then_some("thread-9"));
            let launch = Launch {
                session: &s,
                resume,
                initial_prompt: Some("--flag-shaped task"),
                chat: false,
                ask_first: true,
            };
            for guidance in [None, Some(""), Some(" \n"), Some("Delegate when useful")] {
                let actual = args(command(&s, &launch, "/bin/sh", &path, guidance, &vars));
                assert_eq!(actual[0], "--no-daemon");
                let configs: Vec<_> = actual.windows(2).filter(|a| a[0] == "-c").map(|a| a[1].as_str()).collect();
                let enabled = guidance.is_some_and(|g| !g.trim().is_empty());
                assert_eq!(configs.len(), if enabled { 4 } else { 3 });
                for (key, expected) in vars.iter().take(3) {
                    let prefix = format!("shell_environment_policy.set.{key}=");
                    let value = configs.iter().find_map(|c| c.strip_prefix(&prefix)).unwrap();
                    assert!(!value.contains('\u{7f}'), "TOML requires DEL to be escaped");
                    assert_eq!(serde_json::from_str::<String>(value).unwrap(), *expected);
                }
                assert_eq!(configs.iter().any(|c| c.starts_with("developer_instructions=")), enabled);
                for forbidden in
                    ["TOKEN", "must-not-appear", "UNRELATED_KEY", "also-private", "PATH", "sandbox", "approval_policy"]
                {
                    assert!(!actual.iter().any(|a| a.contains(forbidden)), "{forbidden}: {actual:?}");
                }
                let tail = if resume { ["resume", "thread-9"] } else { ["--", "--flag-shaped task"] };
                assert_eq!(&actual[actual.len() - 2..], tail);
            }
        }
    }
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod codex_ownership_tests {
    use super::*;
    use crate::store::Store;
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};
    use uuid::Uuid;

    // Both processes run in the same folder and share CODEX_HOME. Each can be told when
    // to open its own rollout, and keeps its writable descriptor until the test ends.
    struct Cli(Child);
    impl Drop for Cli {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn cli(cwd: &Path, root: &Path, id: Uuid, source: serde_json::Value) -> Cli {
        let mut cmd = Command::new("/bin/sh");
        cmd.current_dir(cwd)
            .arg("-c")
            .arg(
                r#"
            while IFS= read -r action; do
                case "$action" in
                open) exec 9>>"$1"; printf '%s\n' "$2" >&9 ;;
                readonly) exec 8<"$1" ;;
                nested) /bin/sh -c 'exec 6>>"$1"; printf "%s\n" "$2" >&6; printf "ready\n"; IFS= read -r _' child "$1" "$2"; continue ;;
                extra) exec 7>>"$3"; printf '%s\n' "$4" >&7 ;;
                esac
                printf 'ready\n'
            done
        "#,
            )
            .arg("test-writer");
        for (id, source) in [(id, source), (Uuid::new_v4(), serde_json::json!("cli"))] {
            let file = root.join(format!("rollout-test-{id}.jsonl"));
            let meta = serde_json::json!({"type":"session_meta","payload":{"id":id,"cwd":cwd,"source":source}});
            cmd.arg(file).arg(meta.to_string());
        }
        Cli(cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap())
    }

    impl Cli {
        fn action(&mut self, action: &str) {
            writeln!(self.0.stdin.as_mut().unwrap(), "{action}").unwrap();
            let mut ack = String::new();
            BufReader::new(self.0.stdout.as_mut().unwrap()).read_line(&mut ack).unwrap();
            assert_eq!(ack, "ready\n");
        }
        fn observer(&self) -> codex::Writer {
            codex::Writer::new(pty::proc(self.0.id()).unwrap(), Path::new("/bin/sh"), &[])
        }
    }

    fn runtime(id: Uuid, pid: u32, identity: RunIdentity) -> Rt {
        let rt = Rt::new(id, Tool::Codex, super::super::term::Size::clamped(80, 24));
        let (input, _) = mpsc::channel();
        let mut state = rt.lock();
        state.run_seq = identity.seq;
        state.run = Some(Run {
            identity,
            attempts: Default::default(),
            pid,
            input,
            master: File::open("/dev/null").unwrap().into(),
            chat: false,
            stopped: false,
        });
        drop(state);
        rt
    }

    #[test]
    fn reverse_order_overlapping_codex_writers_resume_their_own_threads() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().canonicalize().unwrap();
        let root = cwd.join("sessions");
        std::fs::create_dir(&root).unwrap();
        let store = Store::open_in_memory().unwrap();
        let opened = crate::projects::open_folder(&store, cwd.to_str().unwrap()).unwrap();
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let mut worker_a = cli(&cwd, &root, a, serde_json::json!("cli"));
        let mut worker_b = cli(&cwd, &root, b, serde_json::json!("cli"));
        let mut a_obs = worker_a.observer();
        let mut b_obs = worker_b.observer();
        worker_b.action("open");
        assert!(a_obs.thread(&root, &cwd).is_none());
        assert_eq!(b_obs.thread(&root, &cwd).unwrap().1, b);
        worker_a.action("open");
        let identity = RunIdentity { instance: Uuid::new_v4(), seq: 1 };
        let program = cwd.join("codex");
        std::os::unix::fs::symlink("/bin/echo", &program).unwrap();
        for (mut obs, expected) in [(a_obs, a), (b_obs, b)] {
            let mut s = super::tests::session(Tool::Codex, None);
            s.project_id = opened.project.id;
            s.workspace_id = opened.workspace.id;
            s.cwd = cwd.to_str().unwrap().into();
            record::insert(&store, &s, &super::super::Origin::default()).unwrap();
            let rt = runtime(s.id, obs.leader.pid, identity);
            let (writer, thread) = obs.thread(&root, &cwd).unwrap();
            assert_eq!(thread, expected);
            // The same pid after a restart, or no longer managed, cannot claim for the
            // old generation even though that process is still holding the descriptor.
            let mut previous = rt.lock().run.take().unwrap();
            assert!(!store.with(|c| claim_codex_thread(c, &rt, identity, obs.leader, writer, thread)).unwrap());
            previous.identity.seq += 1;
            rt.lock().run = Some(previous);
            assert!(!store.with(|c| claim_codex_thread(c, &rt, identity, obs.leader, writer, thread)).unwrap());
            let current = rt.lock().run.as_ref().unwrap().identity;
            assert!(store.with(|c| claim_codex_thread(c, &rt, current, obs.leader, writer, thread)).unwrap());
            assert!(!store.with(|c| claim_codex_thread(c, &rt, current, obs.leader, writer, Uuid::new_v4())).unwrap());

            let saved = record::get(&store, s.id).unwrap().session;
            let resume = Launch { session: &saved, resume: true, initial_prompt: None, chat: false, ask_first: true };
            let (program, args) = command(&saved, &resume, "/bin/sh", cwd.to_str().unwrap(), None, &[]).unwrap();
            let echoed = Command::new(program).args(args).output().unwrap();
            assert_eq!(String::from_utf8(echoed.stdout).unwrap().trim_end(), format!("--no-daemon resume {expected}"));
        }
    }

    #[test]
    fn read_only_subagent_exec_and_ambiguous_rollouts_cannot_supply_a_parent_thread() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().canonicalize().unwrap();
        for source in
            [serde_json::json!({"subagent":{"thread_spawn":{}}}), serde_json::json!("exec"), serde_json::Value::Null]
        {
            let mut child = cli(&cwd, &cwd, Uuid::new_v4(), source);
            child.action("open");
            assert!(child.observer().thread(&cwd, &cwd).is_none());
        }
        let id = Uuid::new_v4();
        let mut child = cli(&cwd, &cwd, id, serde_json::json!("cli"));
        child.action("open");
        let mut reader = cli(&cwd, &cwd, id, serde_json::json!("cli"));
        reader.action("readonly");
        assert!(reader.observer().thread(&cwd, &cwd).is_none());
        let mut parent = cli(&cwd, &cwd, Uuid::new_v4(), serde_json::json!("cli"));
        parent.action("nested");
        assert!(parent.observer().thread(&cwd, &cwd).is_none());
        child.action("extra");
        assert!(child.observer().thread(&cwd, &cwd).is_none());
    }

    // The parent test invokes this exact test in temporary executables named node and
    // codex, mirroring both versions of the official wrapper without an npm install.
    #[test]
    fn npm_writer_fixture() {
        use std::os::unix::process::CommandExt;
        let Some(file) = std::env::var_os("RUNWICK_TEST_ROLLOUT") else { return };
        if let Some(native) = std::env::var_os("RUNWICK_TEST_CODEX_BIN") {
            let mut command = Command::new(native);
            command.args(std::env::args_os().skip(1)).env_remove("RUNWICK_TEST_CODEX_BIN");
            if std::env::var_os("RUNWICK_TEST_EXEC").is_some() {
                panic!("exec failed: {}", command.exec());
            }
            assert!(command.status().unwrap().success());
            return;
        }
        let mut file = std::fs::File::create(file).unwrap();
        writeln!(file, "{}", std::env::var("RUNWICK_TEST_META").unwrap()).unwrap();
        let mut stop = String::new();
        std::io::stdin().read_line(&mut stop).unwrap();
    }

    #[test]
    fn npm_launcher_follows_its_forwarded_native_command_in_both_launch_modes() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().canonicalize().unwrap();
        let dir = cwd.join("@openai/codex/bin");
        std::fs::create_dir_all(&dir).unwrap();
        let js = dir.join("codex.js");
        std::fs::write(&js, []).unwrap();
        let node = cwd.join("node");
        let native = cwd.join("codex");
        for binary in [&node, &native] {
            std::fs::copy(std::env::current_exe().unwrap(), binary).unwrap();
        }
        for spawns in [true, false] {
            let id = Uuid::new_v4();
            let file = cwd.join(format!("rollout-test-{id}.jsonl"));
            let args = [OsString::from("--exact"), "sessions::run::codex_ownership_tests::npm_writer_fixture".into()];
            let meta = serde_json::json!({"type":"session_meta","payload":{"id":id,"cwd":cwd,"source":"cli"}});
            let mut cmd = Command::new(&node);
            cmd.args(&args)
                .env("RUNWICK_TEST_CODEX_BIN", &native)
                .env("RUNWICK_TEST_META", meta.to_string())
                .env("RUNWICK_TEST_ROLLOUT", file);
            if !spawns {
                cmd.env("RUNWICK_TEST_EXEC", "1");
            }
            let mut launcher = Cli(cmd.stdin(Stdio::piped()).stdout(Stdio::null()).spawn().unwrap());
            let leader = pty::proc(launcher.0.id()).unwrap();
            let mut obs = codex::Writer::new(leader, &js, &args);
            // macOS can hold a new process before its first instruction while security
            // checks queue up behind the other tests, so allow far more than it needs.
            let deadline = Instant::now() + Duration::from_secs(60);
            let (writer, thread) = loop {
                if let Some(found) = obs.thread(&cwd, &cwd) {
                    break found;
                }
                assert!(launcher.0.try_wait().unwrap().is_none(), "launcher exited before opening its rollout");
                assert!(Instant::now() < deadline, "native writer was never identified");
                std::thread::sleep(Duration::from_millis(10));
            };
            assert_eq!(thread, id);
            assert_eq!(writer != leader, spawns);
            if spawns {
                assert!(codex::Writer::new(leader, &js, &[]).thread(&cwd, &cwd).is_none());
            }
            drop(launcher.0.stdin.take());
            assert!(launcher.0.wait().unwrap().success());
        }
    }
}
