//! Chat with an AI CLI (docs/assistant-chat.md). The CLI runs like any other run of a session
//! (`sessions::run`), with pipes for its input and output, and talks in structured messages; this
//! module turns them into the items a window draws, and what the person does into messages. The
//! assistant and the sessions of projects can be run this way ([`can`]).

mod claude;
mod codex;
mod steps;
mod timeline;
pub(crate) mod trust;

use crate::host::{Ctx, Host};
use crate::router::Router;
use crate::sessions::{self, attention, record};
use crate::store::{Store, db_err};
use runwick_core::api::chat::*;
use runwick_core::api::sessions::{
    AfterStop, Attention, AttentionKind, ExpectedRun, Restart, Session, SessionId, Tool,
};
use runwick_core::rpc::{RpcError, codes, to_value, topic};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;
use std::sync::Arc;
use std::time::{Duration, Instant};
use timeline::Timeline;
use uuid::Uuid;

pub const MIGRATION: &str = "CREATE TABLE assistant_chat (session_id BLOB PRIMARY KEY, mode TEXT NOT NULL);";

/// Windows hear of changes at most this often.
const TELL_GAP: Duration = Duration::from_millis(40);
/// A CLI that does not stop its answer within this time is ended when asked again.
const STOP_PATIENCE: Duration = Duration::from_secs(4);
/// The start of a run and the record of its end take no longer than this.
const SETTLE: Duration = Duration::from_secs(5);
/// Kept of what the CLI writes to its error output, to say why it ended.
const HEARD: usize = 2048;

/// What a line of the CLI leads to besides a change of the list.
#[derive(Default)]
struct Out {
    /// Messages to the CLI.
    send: Vec<Value>,
    /// The CLI answered for the first time.
    ready: bool,
    /// The id under which Codex has saved the conversation.
    thread: Option<Uuid>,
}

enum Cli {
    Claude(claude::Claude),
    Codex(codex::Codex),
}

/// What the AI is told when the person declines.
fn deny_text() -> &'static str {
    "The person declined this. Do not try to get the same effect another way."
}

/// The chat of a session, kept while the host runs: also between the runs.
pub struct Chat {
    list: Timeline,
    cli: Cli,
    ready: bool,
    told: Option<Instant>,
    stopping: Option<Instant>,
    heard: String,
    /// The person answers what the CLI asks permission for; else it is allowed at once.
    ask_first: bool,
}

/// What the rest of the host does after a line.
#[derive(Default)]
pub struct After {
    pub send: Vec<u8>,
    pub thread: Option<Uuid>,
    /// An answer ended.
    pub ended: bool,
}

impl Chat {
    /// The chat of a run that starts; `old` is the one of the runs before it.
    pub fn begin(old: Option<Chat>, s: &Session, resume: bool, guidance: Option<String>, ask_first: bool) -> Chat {
        let cli = match s.tool {
            Tool::Codex => {
                let thread = s.provider_conv_id.clone().filter(|_| resume);
                Cli::Codex(codex::Codex::new(s.cwd.clone(), thread, guidance, ask_first))
            }
            _ => Cli::Claude(claude::Claude::default()),
        };
        let mut list = old.map_or_else(Timeline::new, |c| c.list);
        list.touch();
        Chat { list, cli, ready: false, told: None, stopping: None, heard: String::new(), ask_first }
    }

    /// The first messages to the CLI.
    pub fn greeting(&self) -> Vec<u8> {
        bytes(&match &self.cli {
            Cli::Claude(c) => c.start(),
            Cli::Codex(c) => c.start(),
        })
    }

    pub fn line(&mut self, line: &[u8]) -> After {
        let Ok(v) = serde_json::from_slice::<Value>(line) else { return After::default() };
        let before = self.list.turn();
        let out = match &mut self.cli {
            Cli::Claude(c) => c.line(&mut self.list, &v),
            Cli::Codex(c) => c.line(&mut self.list, &v),
        };
        self.ready |= out.ready;
        let mut send = bytes(&out.send);
        if !self.ask_first {
            // The CLI is started so that it does not ask; some of its requests come anyway.
            while let Some(id) = self.list.open_permission() {
                match self.answer(id, &Answer::Allow) {
                    Ok(more) => send.extend(more),
                    Err(_) => break,
                }
            }
        }
        let ended = before != Turn::Idle && self.list.turn() == Turn::Idle;
        if ended {
            self.stopping = None;
        }
        After { send, thread: out.thread, ended }
    }

    /// A message to the AI; the caller made sure that nothing is being answered.
    pub fn say(&mut self, text: &str, images: &[ChatImage], by_runwick: bool) -> Vec<u8> {
        self.list.push(Body::Sent { text: text.into(), by_runwick, images: images.len() as u32 });
        self.list.set_turn(Turn::Working);
        bytes(&match &mut self.cli {
            Cli::Claude(c) => c.say(text, images),
            Cli::Codex(c) => c.say(text, images),
        })
    }

    fn answer(&mut self, id: Uuid, answer: &Answer) -> Result<Vec<u8>, RpcError> {
        let gone = || RpcError::new(codes::CONFLICT, "이미 끝난 질문이에요");
        let ask = self.list.ask(id).filter(|a| a.end.is_none()).cloned().ok_or_else(gone)?;
        let (end, chosen) = match answer {
            Answer::Deny => (AskEnd::Denied, Vec::new()),
            Answer::Choose(chosen)
                if !chosen.is_empty()
                    && chosen.len() == ask.questions.len()
                    && chosen.iter().all(|c| !c.is_empty()) =>
            {
                let hide =
                    |(q, c): (&Question, &Vec<String>)| if q.secret { vec!["•••".into()] } else { c.clone() };
                (AskEnd::Answered, ask.questions.iter().zip(chosen).map(hide).collect())
            }
            Answer::Allow if ask.questions.is_empty() => (AskEnd::Allowed, Vec::new()),
            Answer::AllowAlways if ask.always.is_some() => (AskEnd::Allowed, Vec::new()),
            _ => return Err(RpcError::invalid("이 질문에 맞는 답이 아니에요")),
        };
        let send = match &mut self.cli {
            Cli::Claude(c) => c.answer(&ask, answer),
            Cli::Codex(c) => c.answer(&ask, answer),
        };
        self.list.end_ask(id, end, chosen);
        Ok(bytes(&send))
    }

    /// Ask the CLI to stop its answer. `None`: it did not do so when asked before.
    fn stop(&mut self) -> Option<Vec<u8>> {
        if let Some(asked) = self.stopping {
            return (asked.elapsed() < STOP_PATIENCE).then(Vec::new);
        }
        self.stopping = Some(Instant::now());
        self.list.set_turn(Turn::Stopping);
        Some(bytes(&match &mut self.cli {
            Cli::Claude(c) => c.stop(),
            Cli::Codex(c) => c.stop(),
        }))
    }

    /// What the CLI wrote to its error output.
    pub fn hear(&mut self, data: &[u8]) {
        self.heard.push_str(&String::from_utf8_lossy(data));
        if self.heard.len() > HEARD {
            let mut from = self.heard.len() - HEARD;
            while !self.heard.is_char_boundary(from) {
                from += 1;
            }
            self.heard.drain(..from);
        }
    }

    /// The process is gone. `stopped`: somebody ended it.
    pub fn end(&mut self, tool: Tool, code: Option<i32>, stopped: bool) {
        let working = self.list.turn() != Turn::Idle;
        let why = plain(&self.heard);
        if attention::resume_failures(tool, &why) > 0 {
            self.list.note("저장된 대화를 찾지 못해 이어 갈 수 없어요. 새 대화로 시작해 주세요.", true);
        } else if stopped {
            if working {
                self.list.note("CLI를 끝내서 답이 멈췄어요", false);
            }
        } else if working || !self.ready || code != Some(0) {
            let name = tool.label();
            let code = code.map(|c| format!(" (코드 {c})")).unwrap_or_default();
            let why = if why.is_empty() { String::new() } else { format!("\n{why}") };
            self.list.note(format!("{name}가 갑자기 끝났어요{code}. 메시지를 보내면 다시 시작해요.{why}"), true);
        }
        self.list.close();
        self.list.touch();
        self.stopping = None;
    }

    /// The error output of the CLI.
    pub fn complaint(&self) -> String {
        plain(&self.heard)
    }

    pub fn ready(&self) -> bool {
        self.ready
    }

    /// Whether the CLI has a login; `None` until it said so. Claude Code says it with its answer.
    fn login(&self) -> Option<bool> {
        match &self.cli {
            Cli::Claude(_) => Some(true),
            Cli::Codex(c) => c.login,
        }
    }

    /// Whether a message handed over now would be answered.
    pub fn takes(&self) -> bool {
        self.idle() && self.login() != Some(false)
    }

    /// Nothing is being answered, so a message can be sent.
    pub fn idle(&self) -> bool {
        self.list.turn() == Turn::Idle
    }

    /// The AI works; not while it waits for the person.
    pub fn working(&self) -> bool {
        !self.idle() && self.list.open_ask().is_none()
    }

    /// What waits for the person.
    pub fn attention(&self) -> Option<Attention> {
        let (ask, since) = self.list.open_ask()?;
        let kind = if ask.questions.is_empty() { AttentionKind::Approval } else { AttentionKind::Choice };
        let text = ask.questions.first().map_or(&ask.title, |q| &q.text);
        Some(Attention { kind, text: text.clone(), since })
    }

    /// What the windows are to be told now; or when, if it is too early.
    pub fn news(&mut self, session_id: SessionId, running: bool, now: Instant) -> Result<Option<ChatEvent>, Instant> {
        if !self.list.has_news() {
            return Ok(None);
        }
        if let Some(next) = self.told.map(|t| t + TELL_GAP).filter(|next| now < *next) {
            return Err(next);
        }
        self.told = Some(now);
        Ok(self.list.news(running).map(|delta| ChatEvent { session_id, delta: Some(delta) }))
    }
}

/// One JSON message per line.
fn bytes(messages: &[Value]) -> Vec<u8> {
    messages.iter().flat_map(|m| format!("{m}\n").into_bytes()).collect()
}

/// The last lines of terminal output, without its control sequences.
fn plain(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' if chars.next_if_eq(&'[').is_some() => {
                while chars.next().is_some_and(|c| !('@'..='~').contains(&c)) {}
            }
            '\n' => out.push('\n'),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    let lines: Vec<&str> = out.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    lines[lines.len().saturating_sub(4)..].join("\n")
}

/// Arguments that make the CLI talk in messages. `allow` are rules for Claude Code.
pub fn args(tool: Tool) -> &'static [&'static str] {
    match tool {
        Tool::Codex => &["app-server"],
        _ => &claude::ARGS,
    }
}

/// Arguments that let the CLI do everything without asking. Those of Codex go before its command.
/// Checked with Claude Code 2.1.358 and codex-cli 0.180.0.
pub fn allow_all(tool: Tool) -> &'static [&'static str] {
    match tool {
        Tool::Codex => &["-c", "approval_policy=\"never\"", "-c", "sandbox_mode=\"danger-full-access\""],
        Tool::Claude => &["--permission-mode", "bypassPermissions"],
        Tool::Shell => &[],
    }
}

fn saved(store: &Store, id: SessionId) -> Option<Mode> {
    let mode = store.with(|c| {
        c.query_row("SELECT mode FROM assistant_chat WHERE session_id = ?1", [id], |r| r.get::<_, String>(0)).optional()
    });
    match mode.ok()??.as_str() {
        "chat" => Some(Mode::Chat),
        _ => Some(Mode::Terminal),
    }
}

/// Remember how a conversation is run.
pub(crate) fn save(c: &Connection, id: SessionId, mode: Mode) -> rusqlite::Result<()> {
    let mode = if mode == Mode::Chat { "chat" } else { "terminal" };
    c.execute(
        "INSERT INTO assistant_chat (session_id, mode) VALUES (?1, ?2)
         ON CONFLICT (session_id) DO UPDATE SET mode = excluded.mode",
        params![id, mode],
    )?;
    Ok(())
}

/// Whether a session can be run as a chat: one of this computer that the person talks to. A worker
/// keeps its terminal, which its parent and the person look at.
pub(crate) fn can(store: &Store, s: &Session) -> bool {
    s.tool.is_agent()
        && s.origin_device.is_none()
        && (s.parent_id.is_none() || crate::assistant::is_assistant(store, s))
}

/// Whether the next run of a session is a chat. A conversation from before there was a chat runs
/// in its terminal until the person writes in the chat.
pub fn wanted(store: &Store, s: &Session) -> bool {
    saved(store, s.id) == Some(Mode::Chat) && can(store, s)
}

pub fn register(r: &mut Router) {
    use crate::assistant::person;
    r.add::<ChatGet, _, _>(|ctx: Ctx, p: ChatRef| async move { view(&ctx.host, p.session_id) });
    r.add_guarded::<ChatSend, _, _, _, _>(
        person,
        |ctx: Ctx, (), p: ChatMessage| async move { send(&ctx.host, p).await },
    );
    r.add_guarded::<ChatAnswerAsk, _, _, _, _>(person, |ctx: Ctx, (), p: ChatAnswer| async move {
        with_run(&ctx.host, p.session_id, |chat| chat.answer(p.ask, &p.answer))
    });
    r.add_guarded::<ChatStop, _, _, _, _>(person, |ctx: Ctx, (), p: ChatRef| async move {
        stop(&ctx.host, p.session_id).await
    });
    r.add_guarded::<ChatMode, _, _, _, _>(
        person,
        |ctx: Ctx, (), p: SetMode| async move { set_mode(&ctx.host, p).await },
    );
}

/// A session that can chat.
fn own(host: &Host, id: SessionId) -> Result<Session, RpcError> {
    let s = sessions::session_record(&host.store, id)?;
    if !can(&host.store, &s) {
        return Err(RpcError::new(codes::UNSUPPORTED, "이 세션은 채팅으로 쓸 수 없어요"));
    }
    Ok(s)
}

fn view(host: &Host, id: SessionId) -> Result<ChatView, RpcError> {
    own(host, id)?;
    let saved = saved(&host.store, id);
    let mut view = ChatView {
        session_id: id,
        mode: saved.unwrap_or(Mode::Chat),
        running: false,
        turn: Turn::Idle,
        epoch: Uuid::nil(),
        rev: 0,
        since: None,
        items: Vec::new(),
    };
    let Some(rt) = host.sessions.get(id) else { return Ok(view) };
    let st = rt.lock();
    view.running = st.run.is_some();
    if st.run.as_ref().is_some_and(|r| !r.chat) {
        view.mode = Mode::Terminal;
    }
    if let Some(chat) = &st.chat {
        let list = &chat.list;
        (view.turn, view.epoch, view.rev) = (list.turn(), list.epoch(), list.rev());
        (view.since, view.items) = (Some(list.since()), list.items().to_vec());
    }
    Ok(view)
}

/// Do something with the chat of a running conversation and send what it has for the CLI.
fn with_run(
    host: &Host,
    id: SessionId,
    f: impl FnOnce(&mut Chat) -> Result<Vec<u8>, RpcError>,
) -> Result<(), RpcError> {
    let ended = || RpcError::new(codes::CONFLICT, "대화가 실행 중이 아니에요");
    let rt = host.sessions.get(id).ok_or_else(ended)?;
    let mut st = rt.lock();
    if st.chatting().is_none() {
        return Err(ended());
    }
    let data = st.chat.as_mut().map(f).ok_or_else(ended)??;
    if !data.is_empty() && !st.send_input(data) {
        return Err(ended());
    }
    st.attention = st.chat.as_ref().and_then(Chat::attention);
    drop(st);
    host.sessions.wake();
    Ok(())
}

/// Wait a moment for a run that starts, or whose end is being recorded.
async fn settled(host: &Host, id: SessionId) {
    let until = Instant::now() + SETTLE;
    while Instant::now() < until
        && host.sessions.get(id).is_some_and(|rt| {
            let st = rt.lock();
            st.run.is_none() && st.run_active()
        })
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Whether the running CLI needs a login before it can answer. Waits a moment for it to say so.
async fn login_missing(host: &Host, id: SessionId) -> bool {
    let until = Instant::now() + SETTLE;
    while Instant::now() < until {
        let login = host.sessions.get(id).and_then(|rt| rt.lock().chatting().map(Chat::login));
        match login {
            Some(None) => tokio::time::sleep(Duration::from_millis(20)).await,
            Some(Some(login)) => return !login,
            None => return false,
        }
    }
    false
}

/// Write a message into the running chat. False when nothing runs.
fn deliver(host: &Host, id: SessionId, text: &str, images: &[ChatImage]) -> Result<bool, RpcError> {
    let busy = |text: &str| RpcError::new(codes::BUSY, text);
    let Some(rt) = host.sessions.get(id) else { return Ok(false) };
    {
        let st = rt.lock();
        match (&st.run, st.run_active()) {
            (None, false) => return Ok(false),
            (None, true) => return Err(busy("CLI를 시작하거나 끝내는 중이에요. 잠시 뒤 다시 보내 주세요")),
            (Some(run), _) if !run.chat => return Err(busy("터미널 보기에서 실행 중인 대화예요")),
            _ => {}
        }
    }
    with_run(host, id, |chat| {
        if !chat.idle() {
            return Err(busy("아직 답하는 중이에요"));
        }
        Ok(chat.say(text, images, false))
    })?;
    Ok(true)
}

async fn send(host: &Arc<Host>, p: ChatMessage) -> Result<(), RpcError> {
    let text = p.text.trim();
    if text.is_empty() && p.images.is_empty() {
        return Err(RpcError::invalid("보낼 글이 없어요"));
    }
    check_images(&p.images).map_err(RpcError::invalid)?;
    let session = own(host, p.session_id)?;
    settled(host, session.id).await;
    // Only a new process notices that the person has logged in since.
    let renew = login_missing(host, session.id).await;
    if !renew && deliver(host, session.id, text, &p.images)? {
        return Ok(());
    }
    may_chat(host, &session).await?;
    let info = sessions::session_info(host, session.id)?;
    let seen = match info.live.as_ref().and_then(|l| l.run) {
        Some(run) if renew => ExpectedRun::Running(run),
        _ => ExpectedRun::ended(&info),
    };
    host.store.with(|c| save(c, session.id, Mode::Chat)).map_err(db_err)?;
    run(host, &session, seen, (100, 30)).await?;
    if login_missing(host, session.id).await {
        return Err(RpcError::new(codes::DENIED, codex::LOGIN));
    }
    match deliver(host, session.id, text, &p.images)? {
        true => Ok(()),
        false => Err(RpcError::internal(format!("{}가 시작하자마자 끝났어요", session.tool.label()))),
    }
}

/// See [`trust`].
async fn may_chat(host: &Arc<Host>, s: &Session) -> Result<(), RpcError> {
    let (h, session) = (host.clone(), s.clone());
    let asks = tokio::task::spawn_blocking(move || trust::asks_first(&h.store, &session)).await.unwrap_or(true);
    if asks { Err(RpcError::new(codes::DENIED, trust::ASK_FIRST)) } else { Ok(()) }
}

/// Run a conversation again, with what was said in it if any of it was saved.
async fn run(host: &Arc<Host>, s: &Session, seen: ExpectedRun, (cols, rows): (u16, u16)) -> Result<(), RpcError> {
    let (h, session) = (host.clone(), s.clone());
    let resume = tokio::task::spawn_blocking(move || crate::records::conversation_saved(&h.store, &session))
        .await
        .unwrap_or(false);
    let restart = Restart { id: s.id, resume, cols, rows };
    let info = sessions::restart_expected(host.clone(), restart, Some(seen)).await?;
    match info.live.and_then(|l| l.error) {
        Some(error) => Err(RpcError::internal(error)),
        None => Ok(()),
    }
}

async fn stop(host: &Arc<Host>, id: SessionId) -> Result<(), RpcError> {
    let mut deaf = false;
    with_run(host, id, |chat| {
        if chat.idle() {
            return Ok(Vec::new());
        }
        let data = chat.stop();
        deaf = data.is_none();
        Ok(data.unwrap_or_default())
    })?;
    if deaf {
        sessions::stop_session(host, id, true).await?;
    }
    Ok(())
}

async fn set_mode(host: &Arc<Host>, p: SetMode) -> Result<ChatView, RpcError> {
    let session = own(host, p.session_id)?;
    if session.archived {
        return Err(RpcError::new(codes::BUSY, "보관한 대화예요"));
    }
    if p.mode == Mode::Chat {
        may_chat(host, &session).await?;
    }
    let info = sessions::session_info(host, session.id)?;
    let running = info.live.as_ref().and_then(|l| l.run);
    let (chats, used) = host.sessions.get(session.id).map_or((false, false), |rt| {
        let st = rt.lock();
        (st.chatting().is_some(), st.has_input)
    });
    let asks = |l: &runwick_core::api::sessions::SessionLive| {
        l.attention.as_ref().is_some_and(|a| a.kind != AttentionKind::Notify)
    };
    let same = running.is_some() && chats == (p.mode == Mode::Chat);
    // A terminal in which nobody wrote yet may ask about its folder; that can be left unanswered.
    if running.is_some() && !same && (chats || used) {
        let busy = |text: &str| Err(RpcError::new(codes::BUSY, text));
        match &info.live {
            Some(l) if asks(l) => return busy("확인을 기다리는 중이에요. 답한 뒤에 바꿔 주세요"),
            Some(l) if l.busy => return busy("답하는 중이에요. 끝나거나 멈춘 뒤에 바꿔 주세요"),
            _ => {}
        }
    }
    if running.is_some() && !same && !chats && host.sessions.typed_line(session.id) {
        let text = "터미널에 보내지 않은 글이 있어요. 보내거나 Ctrl-U로 지운 뒤에 바꿔 주세요";
        return Err(RpcError::new(codes::BUSY, text));
    }
    host.store.with(|c| save(c, session.id, p.mode)).map_err(db_err)?;
    match (p.mode, running) {
        _ if same => {}
        // It starts with the next message.
        (Mode::Chat, None) => {}
        // A session of a project is started again by the person, as from any ended terminal.
        (Mode::Terminal, None) if !crate::assistant::is_assistant(&host.store, &session) => {}
        (Mode::Chat, Some(run)) => sessions::stop_expected(host, session.id, false, Some(run), AfterStop::Keep).await?,
        (Mode::Terminal, run) => {
            let seen = run.map_or_else(|| ExpectedRun::ended(&info), ExpectedRun::Running);
            self::run(host, &session, seen, (p.cols, p.rows)).await?;
        }
    }
    again(host, session.id);
    view(host, session.id)
}

/// Tell the windows to read the chat again.
pub fn again(host: &Host, session_id: SessionId) {
    host.bus.event_to_windows(EVENT_CHAT, to_value(&ChatEvent { session_id, delta: None }));
}

/// Keep the id under which Codex saves a new conversation.
pub fn keep_thread(host: &Host, id: SessionId, thread: Uuid) {
    match host.store.with(|c| record::claim_conv_id(c, id, thread)) {
        Ok(true) => host.bus.changed(&[topic::SESSIONS]),
        Ok(false) => {}
        Err(error) => tracing::warn!(%error, session = %id, "could not save the Codex thread id"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_cli_says_at_its_end_is_readable() {
        assert_eq!(plain("\u{1b}[31mError:\u{1b}[0m no login\r\n\r\n  run /login\r\n"), "Error: no login\nrun /login");
        assert_eq!(plain("1\n2\n3\n4\n5\n"), "2\n3\n4\n5");
    }

    #[test]
    fn every_method_is_for_windows_only() {
        use runwick_core::rpc::Method;
        for name in [ChatGet::NAME, ChatSend::NAME, ChatAnswerAsk::NAME, ChatStop::NAME, ChatMode::NAME] {
            assert!(crate::router::build().has(name) && !crate::router::allowed_without_window(name), "{name}");
        }
    }
}
