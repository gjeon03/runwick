//! Session runtime: CLI processes in PTYs, the host's terminal model of each, attach with an
//! exact snapshot followed by live output, input ownership, and live status.
//!
//! - `term` / `snapshot`: the terminal model and its serialization
//! - `run`: starting and watching a process; `stop`: ending all of it; `pty`: the
//!   pseudo-terminal itself
//! - `env`: the environment of managed terminals (login environment, stripped markers, and the
//!   single hook for the global environment feature: [`Manager::set_env_hook`])
//! - `live`: `session.live` events, prompt recognition, titles
//! - `record`: the `sessions` table

#[cfg(test)]
mod archive_tests;
pub(crate) mod attention;
mod codex;
mod draft;
pub mod env;
mod handoff;
mod live;
mod page;
pub(crate) mod pty;
pub(crate) mod record;
mod rt;
mod run;
mod screens;
mod snapshot;
#[cfg(test)]
mod start_tests;
mod stop;
mod survivors;
pub mod term;

pub(crate) use codex::open_for_writing;
pub use live::visible;

use crate::host::{Client, ClientId, Ctx, Host};
use crate::router::Router;
use crate::store::Migration;
use env::EnvOverlay;
use rt::{Attachment, Rt};
use runwick_core::api::host::{Leftover, ShutdownReport};
use runwick_core::api::projects::ById;
use runwick_core::api::sessions::*;
use runwick_core::rpc::{RpcError, codes, topic};
use runwick_core::wire::Frame;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use term::Size;
use uuid::Uuid;

pub const MIGRATIONS: &[Migration] = &[(
    "0003_sessions",
    "CREATE TABLE sessions (
        id BLOB PRIMARY KEY,
        project_id BLOB NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        workspace_id BLOB NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
        title TEXT NOT NULL,
        title_user_set INTEGER NOT NULL DEFAULT 0,
        tool TEXT NOT NULL,
        provider_conv_id TEXT,
        parent_id BLOB,
        role TEXT,
        cwd TEXT NOT NULL,
        created_at TEXT NOT NULL,
        last_active_at TEXT,
        ended_at TEXT,
        exit_code INTEGER,
        hidden INTEGER NOT NULL DEFAULT 0,
        archived INTEGER NOT NULL DEFAULT 0,
        env_version INTEGER NOT NULL DEFAULT 0,
        -- 1 while a run is alive; after a host restart these are offered for resume.
        was_running INTEGER NOT NULL DEFAULT 0
    );
    CREATE INDEX sessions_workspace ON sessions(workspace_id);
    CREATE INDEX sessions_project ON sessions(project_id);
    CREATE INDEX sessions_parent ON sessions(parent_id);",
)];

/// Grace period between hang-up and kill when stopping a run.
const STOP_GRACE: Duration = Duration::from_secs(3);

/// Supplies the global environment variables for new runs (see `env`).
pub type EnvHook = Arc<dyn Fn(&Host) -> EnvOverlay + Send + Sync>;

/// Told about every run that started (on the starting thread, after the record has the run's
/// environment version), with the overlay it got. Session refresh remembers each run's settings.
pub type StartHook = Arc<dyn Fn(&Host, &Session, &EnvOverlay) + Send + Sync>;

/// Extra instructions given to an agent CLI at launch (collaboration guidance), or `None`.
pub type GuidanceHook = Arc<dyn Fn(&Host, &Session) -> Option<String> + Send + Sync>;

/// Why the host did not go on typing into a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Untyped {
    NotRunning,
    /// An approval, a choice or a sign-in is on the screen.
    Asks,
    /// The person types there, or gave any input after the text went in.
    PersonTypes,
    /// The program takes a paste as keys: a line break would be Enter and a tab a key of its own.
    OneLineOnly,
}

/// A paste that Enter may follow ([`Manager::press_enter`]): the run it went into, and when.
#[derive(Debug, Clone, Copy)]
pub struct Pasted {
    seq: u64,
    at: Instant,
}

#[derive(Default)]
pub struct Manager {
    rts: Mutex<HashMap<SessionId, Arc<Rt>>>,
    lifecycle: Arc<Mutex<Lifecycle>>,
    survivors: Mutex<survivors::Observed>,
    wake: tokio::sync::Notify,
    env_hook: RwLock<Option<EnvHook>>,
    start_hook: RwLock<Option<StartHook>>,
    guidance_hook: RwLock<Option<GuidanceHook>>,
    /// Session token of each live run (see `paths::ENV_SESSION_TOKEN`) → its session.
    tokens: Mutex<HashMap<String, SessionId>>,
}

#[derive(Default, Debug)]
struct Lifecycle {
    changing: HashSet<SessionId>,
    shutting_down: bool,
}

struct SessionChange {
    lifecycle: Arc<Mutex<Lifecycle>>,
    id: SessionId,
}

#[derive(Debug)]
pub(crate) struct ShutdownGuard<'a> {
    manager: &'a Mutex<Lifecycle>,
    confirmed: bool,
}

impl ShutdownGuard<'_> {
    pub(crate) fn confirm(mut self) {
        self.confirmed = true;
    }
}

impl Drop for ShutdownGuard<'_> {
    fn drop(&mut self) {
        if !self.confirmed {
            self.manager.lock().unwrap().shutting_down = false;
        }
    }
}

impl Drop for SessionChange {
    fn drop(&mut self) {
        self.lifecycle.lock().unwrap().changing.remove(&self.id);
    }
}

impl Manager {
    /// A request aimed at the current run must never wait its turn and then stop its successor.
    fn begin_change(&self, id: SessionId) -> Result<Arc<SessionChange>, RpcError> {
        let mut lifecycle = self.lifecycle.lock().unwrap();
        if lifecycle.shutting_down {
            return Err(RpcError::new(codes::BUSY, "실행 관리자가 종료 중이에요"));
        }
        if !lifecycle.changing.insert(id) {
            return Err(RpcError::new(codes::BUSY, "이 세션의 실행 상태를 바꾸는 중이에요"));
        }
        Ok(Arc::new(SessionChange { lifecycle: self.lifecycle.clone(), id }))
    }

    pub(crate) fn begin_shutdown(&self, stop_runs: bool) -> Result<ShutdownGuard<'_>, RpcError> {
        let mut lifecycle = self.lifecycle.lock().unwrap();
        if lifecycle.shutting_down || !lifecycle.changing.is_empty() {
            return Err(RpcError::new(codes::BUSY, "실행 상태가 바뀌는 중이에요. 잠시 후 다시 시도해 주세요"));
        }
        if !stop_runs {
            let count = self.all().into_iter().filter(|rt| rt.lock().run_active()).count();
            if count != 0 {
                return Err(RpcError::new(codes::BUSY, format!("실행 중인 작업 {count}개가 있어 종료하지 않았어요")));
            }
        }
        lifecycle.shutting_down = true;
        Ok(ShutdownGuard { manager: &self.lifecycle, confirmed: false })
    }

    /// A child may have exited while shutdown was stopping the other runs. Let its waiter
    /// finish persisting the exit before this process can go away.
    pub(crate) fn check_shutdown_records(&self) -> Result<(), RpcError> {
        if self.all().iter().any(|rt| rt.lock().run_active()) {
            return Err(RpcError::new(
                codes::BUSY,
                "실행 종료와 기록 저장을 마치는 중이에요. 잠시 후 다시 시도해 주세요",
            ));
        }
        Ok(())
    }

    pub(crate) fn finish_idle_terminals(&self) -> Result<(), RpcError> {
        let mut ended = HashSet::new();
        let mut known = Vec::new();
        for rt in self.all() {
            let mut st = rt.lock();
            if st.run_seq != st.drained_run {
                return Err(RpcError::new(codes::BUSY, "종료된 터미널의 마지막 출력을 읽는 중이에요"));
            }
            if st.last_run.is_some() {
                ended.insert(rt.id);
            }
            known.extend(st.leftover_processes.iter().map(|p| (rt.id, *p)));
            // Retry a pending final snapshot now, before an idle host can release its only copy.
            if st.screen.deadline().is_some() {
                let snapshot = st.screen.snapshot_if_changed();
                drop(st);
                if let Some(snapshot) = snapshot {
                    snapshot.persist(&rt);
                    if rt.lock().screen.deadline().is_some() {
                        return Err(RpcError::internal("마지막 터미널 화면을 저장하지 못했어요. 다시 시도해 주세요."));
                    }
                }
            }
        }
        let mut observed = self.survivors.lock().unwrap();
        if let Some(run) = observed.after_runs(&ended, known) {
            drop(observed);
            self.wake();
            return Err(RpcError::new(
                codes::BUSY,
                format!("이전 실행의 {} (PID {})가 아직 실행 중이에요", run.name, run.pid),
            ));
        }
        Ok(())
    }

    /// A new secret for a run of `id` (any earlier one of that session stops counting).
    pub fn issue_token(&self, id: SessionId) -> String {
        let token = Self::new_token();
        self.register_token(id, token.clone());
        token
    }

    fn new_token() -> String {
        format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
    }

    fn register_token(&self, id: SessionId, token: String) {
        let mut t = self.tokens.lock().unwrap_or_else(|e| e.into_inner());
        t.retain(|_, s| *s != id);
        t.insert(token, id);
    }

    /// The run of `id` ended: its token stops counting.
    pub fn revoke_token(&self, id: SessionId) {
        self.tokens.lock().unwrap_or_else(|e| e.into_inner()).retain(|_, s| *s != id);
    }

    /// The session a token was issued to, while its run lives.
    pub fn session_for_token(&self, token: &str) -> Option<SessionId> {
        self.tokens.lock().unwrap_or_else(|e| e.into_inner()).get(token).copied()
    }
    pub(crate) fn is_running(&self, id: SessionId) -> bool {
        self.get(id).is_some_and(|rt| run::is_running(&rt))
    }

    /// A previously managed process that must finish before restoring a backup.
    pub(crate) fn surviving_run(&self) -> Option<SurvivingRun> {
        self.survivors.lock().unwrap().first()
    }

    /// Sessions whose process is managed by this host.
    pub fn running_ids(&self) -> Vec<Uuid> {
        self.all().into_iter().filter(|rt| run::is_running(rt)).map(|rt| rt.id).collect()
    }

    /// Install the global-environment provider. Applied to runs started afterwards.
    pub fn set_env_hook(&self, hook: EnvHook) {
        if let Ok(mut h) = self.env_hook.write() {
            *h = Some(hook);
        }
    }

    /// Install the run-start observer (see [`StartHook`]).
    pub fn set_start_hook(&self, hook: StartHook) {
        if let Ok(mut h) = self.start_hook.write() {
            *h = Some(hook);
        }
    }

    fn started(&self, host: &Host, session: &Session, overlay: &EnvOverlay) {
        let hook = self.start_hook.read().ok().and_then(|h| h.clone());
        if let Some(f) = hook {
            f(host, session, overlay);
        }
    }

    /// Runtime state of a session for other host features; `None` when it has no runtime here.
    pub fn live(&self, host: &Host, id: SessionId) -> Option<SessionLive> {
        let rt = self.get(id)?;
        let st = rt.lock();
        st.has_runtime().then(|| st.live(id, &host.bus, Instant::now()))
    }

    /// The CLI shows its own input prompt and no dialog (see `attention::ready_for_input`).
    pub fn ready_for_input(&self, id: SessionId) -> bool {
        let Some(rt) = self.get(id) else { return false };
        let st = rt.lock();
        if let Some(chat) = st.chatting() {
            return chat.idle();
        }
        st.run.is_some()
            && attention::ready_for_input(rt.tool, &st.screen.model().screen_lines(), st.screen.model().cursor_row())
    }

    /// See [`rt::RtState::at_first_prompt`].
    pub fn at_first_prompt(&self, id: SessionId) -> bool {
        self.get(id).is_some_and(|rt| rt.lock().at_first_prompt(Instant::now()))
    }

    /// The person left typed text in the session's input without sending it.
    pub fn typed_line(&self, id: SessionId) -> bool {
        self.get(id).is_some_and(|rt| rt.lock().typed_line)
    }

    /// The person handed the session back ("다시 맡기기"): what they typed no longer holds it.
    pub fn forget_typed_line(&self, id: SessionId) {
        if let Some(rt) = self.get(id) {
            rt.lock().typed_line = false;
        }
    }

    /// Time since the person last typed into the session, if they have.
    pub fn since_input(&self, id: SessionId) -> Option<Duration> {
        self.get(id)?.lock().last_input.map(|t| t.elapsed())
    }

    /// Install the launch-guidance provider (see [`GuidanceHook`]). Applied to runs started afterwards.
    pub fn set_guidance_hook(&self, hook: GuidanceHook) {
        if let Ok(mut h) = self.guidance_hook.write() {
            *h = Some(hook);
        }
    }

    /// Launch guidance this session would get now (`None` for none).
    pub fn guidance(&self, host: &Host, session: &Session) -> Option<String> {
        let hook = self.guidance_hook.read().ok().and_then(|h| h.clone());
        hook.and_then(|f| f(host, session))
    }

    /// Type into a running session on the host's behalf (delegation). Not counted as the
    /// person's input. Returns false when nothing is running.
    pub fn type_into(&self, id: SessionId, data: &[u8]) -> bool {
        let Some(rt) = self.get(id) else { return false };
        let mut st = rt.lock();
        st.chatting().is_none() && st.send_input(data.to_vec())
    }

    /// Paste text like a terminal would: bracketed when the program asked for it, so a multi-line
    /// instruction arrives as one input. Enter is sent separately.
    fn paste_into(st: &mut rt::RtState, text: &str) -> bool {
        // Control characters (ESC above all) could end the paste early and act as keys.
        let clean: String = text.chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\t')).collect();
        let data = if st.brackets_pastes() {
            format!("\x1b[200~{clean}\x1b[201~").into_bytes()
        } else {
            // Without bracketed paste every newline would submit a line: send one line.
            clean.split('\n').map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ").into_bytes()
        };
        st.send_input(data)
    }

    /// Whether `text` would arrive as it is, answer no question and go behind no line the person
    /// left, by the screen of this moment.
    pub fn takes_whole(&self, id: SessionId, text: &str) -> Result<(), Untyped> {
        let rt = self.get(id).ok_or(Untyped::NotRunning)?;
        Self::check_whole(&rt, &rt.lock(), text)
    }

    fn check_whole(rt: &Rt, st: &rt::RtState, text: &str) -> Result<(), Untyped> {
        if st.run.is_none() {
            return Err(Untyped::NotRunning);
        }
        if let Some(chat) = st.chatting() {
            return if chat.takes() { Ok(()) } else { Err(Untyped::Asks) };
        }
        if rt.asks(st) {
            return Err(Untyped::Asks);
        }
        if st.typed_line {
            return Err(Untyped::PersonTypes);
        }
        if text.contains(['\n', '\t']) && !st.brackets_pastes() {
            return Err(Untyped::OneLineOnly);
        }
        Ok(())
    }

    /// Paste text into a running session, only where it arrives as it is and answers no question.
    /// The check and the paste are one step: no output of the program comes in between. Until
    /// Enter ([`Self::press_enter`]) the text is a line left unsent, and what the person types
    /// after it is judged with it (`rt::typed_line_after`).
    pub fn paste_whole(&self, id: SessionId, text: &str) -> Result<Pasted, Untyped> {
        let rt = self.get(id).ok_or(Untyped::NotRunning)?;
        let mut st = rt.lock();
        Self::check_whole(&rt, &st, text)?;
        let seq = st.run.as_ref().map(|r| r.identity.seq).ok_or(Untyped::NotRunning)?;
        if st.chatting().is_some() {
            // A message goes whole, so nothing is left for Enter.
            let data = st.chat.as_mut().map(|chat| chat.say(text, &[], true)).unwrap_or_default();
            // Codex gets it when its conversation is open.
            let sent = data.is_empty() || st.send_input(data);
            drop(st);
            self.wake();
            return if sent { Ok(Pasted { seq, at: Instant::now() }) } else { Err(Untyped::NotRunning) };
        }
        if !Self::paste_into(&mut st, text) {
            return Err(Untyped::NotRunning);
        }
        st.typed_line = true;
        Ok(Pasted { seq, at: Instant::now() })
    }

    /// Send what was pasted, unless its run is gone, a question came up, or the person gave any
    /// input after the paste: Enter then could answer the question or send their words. A lone
    /// focus report of their terminal is no such input ([`rt::focus_report`]); a mouse report is,
    /// since a click can act inside the program's screen. The text stays in the input line as a
    /// line left unsent, and nothing is put behind it.
    pub fn press_enter(&self, id: SessionId, pasted: Pasted) -> Result<(), Untyped> {
        let rt = self.get(id).ok_or(Untyped::NotRunning)?;
        let mut st = rt.lock();
        if st.run.as_ref().is_none_or(|r| r.identity.seq != pasted.seq) {
            return Err(Untyped::NotRunning);
        }
        if st.chatting().is_some() {
            return Ok(());
        }
        if rt.asks(&st) {
            return Err(Untyped::Asks);
        }
        if st.last_input_but_focus.is_some_and(|t| t >= pasted.at) {
            return Err(Untyped::PersonTypes);
        }
        if !st.send_input(b"\r".to_vec()) {
            return Err(Untyped::NotRunning);
        }
        st.typed_line = false;
        Ok(())
    }

    /// Plain text of the session's screen (and up to `scrollback` lines above it).
    pub fn screen_text(&self, id: SessionId, scrollback: usize) -> Option<String> {
        self.get(id)?.lock().screen.text(scrollback).ok()
    }

    fn overlay(&self, host: &Host) -> EnvOverlay {
        let hook = self.env_hook.read().ok().and_then(|h| h.clone());
        hook.map(|f| f(host)).unwrap_or_default()
    }

    /// The global-environment overlay a run started now would get. The host's own AI jobs use
    /// it so their CLI call sees the same variables as a CLI started in a terminal.
    pub fn env_overlay(&self, host: &Host) -> EnvOverlay {
        self.overlay(host)
    }

    pub(crate) fn get(&self, id: SessionId) -> Option<Arc<Rt>> {
        self.rts.lock().ok()?.get(&id).cloned()
    }

    /// Runtime state of a session, created on first use. A session without a run on this host
    /// starts from its saved last screen, if there is one.
    fn get_or_create(&self, id: SessionId, tool: Tool, size: Size) -> Arc<Rt> {
        let mut map = self.rts.lock().unwrap_or_else(|e| e.into_inner());
        map.entry(id)
            .or_insert_with(|| match screens::load(id) {
                Some((saved, bytes)) => {
                    let rt = Rt::new(id, tool, saved);
                    rt.lock().screen.restored(&bytes);
                    Arc::new(rt)
                }
                None => Arc::new(Rt::new(id, tool, size)),
            })
            .clone()
    }

    fn forget(&self, id: SessionId) {
        self.rts.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
        screens::remove(id);
    }

    fn all(&self) -> Vec<Arc<Rt>> {
        self.rts.lock().map(|m| m.values().cloned().collect()).unwrap_or_default()
    }

    /// Wake the live-state task (after output or any runtime change).
    pub fn wake(&self) {
        self.wake.notify_one();
    }

    async fn woken(&self) {
        self.wake.notified().await
    }
}

pub fn register(r: &mut Router) {
    r.add::<SessionsList, _, _>(|ctx: Ctx, q: SessionQuery| async move { session_infos(&ctx.host, &q) });
    r.add::<SessionsListPage, _, _>(|ctx: Ctx, q: SessionListRequest| async move { page::fetch(&ctx.host, &q) });
    r.add::<SessionsGet, _, _>(
        |ctx: Ctx, p: ById| async move { Ok(info(&ctx.host, record::get(&ctx.host.store, p.id)?)) },
    );
    r.add::<SessionsStart, _, _>(start);
    r.add::<SessionsHandoff, _, _>(handoff::start);
    r.add::<SessionsSendDraft, _, _>(draft::send);
    r.add::<SessionsAttach, _, _>(|ctx, p| attach(ctx, p, false));
    r.add::<SessionsAttachObserved, _, _>(|ctx, p| attach(ctx, p, true));
    r.add::<SessionsDetach, _, _>(|ctx: Ctx, p: ById| async move {
        if let Some(rt) = ctx.host.sessions.get(p.id) {
            detach(&rt, ctx.client.id);
            ctx.host.sessions.wake();
        }
        Ok(())
    });
    r.add::<SessionsResize, _, _>(|ctx: Ctx, p: Resize| async move {
        let rt = ctx.host.sessions.get(p.id).ok_or_else(|| RpcError::not_found("열려 있지 않은 세션이에요"))?;
        let mut st = rt.lock();
        if !st.may_control(ctx.client.id) {
            return Err(RpcError::new(codes::DENIED, "다른 곳에서 입력 중이라 크기를 바꾸지 않았어요"));
        }
        resize(&mut st, Size::clamped(p.cols, p.rows));
        drop(st);
        ctx.host.sessions.wake();
        Ok(())
    });
    r.add::<SessionsStop, _, _>(|ctx: Ctx, p: Stop| async move { stop_session(&ctx.host, p.id, p.force).await });
    r.add::<SessionsCloseIdleShell, _, _>(|ctx: Ctx, p: CloseIdleShell| async move {
        let host = &ctx.host;
        let _change = host.sessions.begin_change(p.id)?;
        let Some(rt) = host.sessions.get(p.id) else { return Ok(CloseShellResult::Confirm) };
        let Some(outcome) = stop::stop_if(&rt, STOP_GRACE, Some(p.run)).await else {
            return Ok(CloseShellResult::Confirm);
        };
        let mut st = rt.lock();
        st.leftovers = outcome.leftovers;
        host.sessions.wake();
        if st.run_active() || !st.leftovers.is_empty() {
            return Err(RpcError::new(codes::BUSY, "셸의 실행이 남아 있어요. 종료 상태를 확인해 주세요"));
        }
        drop(st);
        // Hide the shell the window closed before a replacement can start.
        record::set_flag(&host.store, p.id, record::Flag::Hidden, true)?;
        host.bus.changed(&[topic::SESSIONS]);
        Ok(CloseShellResult::Stopped)
    });
    r.add::<SessionsRestart, _, _>(restart);
    r.add::<SessionsRestartObserved, _, _>(|ctx: Ctx, p: RestartObserved| async move {
        restart_expected(ctx.host, p.restart, Some(p.expected)).await
    });
    r.add::<SessionsStopObserved, _, _>(|ctx: Ctx, p: StopObserved| async move {
        stop_expected(&ctx.host, p.stop.id, p.stop.force, Some(p.run), p.after).await
    });
    r.add::<SessionsUpdate, _, _>(|ctx: Ctx, u: SessionUpdate| async move { update_session(&ctx.host, u) });
    r.add::<SessionsTakeInput, _, _>(|ctx: Ctx, p: ById| async move {
        let rt = ctx.host.sessions.get(p.id).ok_or_else(|| RpcError::not_found("열려 있지 않은 세션이에요"))?;
        let mut st = rt.lock();
        let Some(a) = st.attachment_mut(ctx.client.id) else {
            return Err(RpcError::invalid("세션을 먼저 열어 주세요"));
        };
        a.interactive = true;
        st.owner = Some(ctx.client.id);
        drop(st);
        ctx.host.sessions.wake();
        Ok(())
    });
    r.add::<SessionsView, _, _>(|ctx: Ctx, p: View| async move {
        if let Some(rt) = ctx.host.sessions.get(p.id) {
            let mut st = rt.lock();
            if let Some(a) = st.attachment_mut(ctx.client.id) {
                a.viewing = p.viewing;
            }
            if p.viewing {
                st.unread = false;
                st.bell_at = None;
            }
            drop(st);
            ctx.host.sessions.wake();
        }
        Ok(())
    });
    r.add::<SessionsScreenText, _, _>(|ctx: Ctx, q: ScreenQuery| async move {
        record::get(&ctx.host.store, q.id)?;
        Ok(ctx
            .host
            .sessions
            .get(q.id)
            .map(|rt| rt.lock().screen.text(q.scrollback))
            .transpose()
            .map_err(RpcError::internal)?
            .unwrap_or_default())
    });
}

/// Records plus runtime state matching a query, for other host features.
pub fn session_infos(host: &Host, q: &SessionQuery) -> Result<Vec<SessionInfo>, RpcError> {
    let candidates = activity_candidates(host, q);
    Ok(record::list(&host.store, q, candidates.as_ref())?.into_iter().map(|s| info(host, s)).collect())
}

fn activity_candidates(host: &Host, q: &SessionQuery) -> Option<HashSet<SessionId>> {
    q.activity_for.as_ref().map(|extra| {
        let mut ids: std::collections::HashSet<SessionId> = extra.iter().copied().collect();
        ids.extend(host.sessions.survivors.lock().unwrap().ids());
        for rt in host.sessions.all() {
            let st = rt.lock();
            if st.run.is_some()
                || matches!(st.phase, Phase::Running | Phase::Starting)
                || st.unread
                || st.bell_at.is_some()
                || st.error.is_some()
            {
                ids.insert(rt.id);
            }
        }
        ids
    })
}

/// A session's record, for other host features.
pub fn session_record(store: &crate::store::Store, id: SessionId) -> Result<Session, RpcError> {
    Ok(record::get(store, id)?.session)
}

/// Record plus runtime state, for other host features.
pub fn session_info(host: &Host, id: SessionId) -> Result<SessionInfo, RpcError> {
    Ok(info(host, record::get(&host.store, id)?))
}

/// Record plus runtime state.
fn info(host: &Host, stored: record::Stored) -> SessionInfo {
    let mut session = stored.session;
    let rt = host.sessions.get(session.id);
    let (live, running) = match &rt {
        Some(rt) => {
            let st = rt.lock();
            let live = st.has_runtime().then(|| st.live(rt.id, &host.bus, Instant::now()));
            // Until the end is announced (after it is recorded) the run still counts as running.
            (live, st.run_active())
        }
        None => (None, false),
    };
    let surviving_run = if running { None } else { host.sessions.survivors.lock().unwrap().get(session.id) };
    session.interrupted = !running && (stored.was_running || surviving_run.is_some());
    session.continues = session.interrupted
        && surviving_run.is_none()
        && session.tool.is_agent()
        && session.parent_id.is_none()
        && session.provider_conv_id.is_some();
    SessionInfo { session, live, has_messages: stored.has_messages, surviving_run }
}

async fn start(ctx: Ctx, p: StartSession) -> Result<SessionInfo, RpcError> {
    start_session(ctx.host.clone(), p).await
}

/// `sessions.start` for other host features (delegation, worktrees): a new session and its run.
pub async fn start_session(host: Arc<Host>, p: StartSession) -> Result<SessionInfo, RpcError> {
    start_session_from(host, p, Origin::default()).await
}

/// What only the host itself may say about a new session; no request carries it.
#[derive(Debug, Default)]
pub(crate) struct Origin {
    /// The ended session whose conversation the new one continues.
    pub source: Option<SessionId>,
    /// The new session is the assistant (`assistant::is_assistant`) and may operate Runwick.
    pub assistant: bool,
    /// It runs as a chat; for a session of a project the request says so.
    pub chat: bool,
    /// The assistant that starts it for the person.
    pub owner: Option<SessionId>,
    /// The new session continues a conversation its CLI already has.
    pub import: Option<Imported>,
}

/// A conversation from outside Runwick (`crate::import`).
#[derive(Debug, Clone)]
pub(crate) struct Imported {
    pub conversation: String,
    /// Where it was started; its CLI finds it only from there.
    pub cwd: String,
}

pub(crate) async fn start_session_from(
    host: Arc<Host>,
    p: StartSession,
    mut origin: Origin,
) -> Result<SessionInfo, RpcError> {
    let ws = crate::projects::get_workspace(&host.store, p.workspace_id)?;
    if ws.remote.is_some() {
        return Err(RpcError::invalid("다른 기기의 작업 공간은 그 기기에서 실행해요"));
    }
    let title = p.title.as_deref().map(str::trim).filter(|t| !t.is_empty());
    let session = Session {
        id: Uuid::now_v7(),
        project_id: ws.project_id,
        workspace_id: ws.id,
        title: title.map(str::to_string).unwrap_or_else(|| p.tool.label().to_string()),
        // The name of an imported conversation is the CLI's, not one the person chose here.
        title_user_set: title.is_some() && origin.import.is_none(),
        tool: p.tool,
        provider_conv_id: match &origin.import {
            Some(i) => Some(i.conversation.clone()),
            None => (p.tool == Tool::Claude).then(|| Uuid::new_v4().to_string()),
        },
        parent_id: p.parent_id,
        source_session_id: origin.source,
        role: p.role.clone(),
        cwd: origin.import.as_ref().map_or_else(|| ws.path.clone(), |i| i.cwd.clone()),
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
    };
    if p.chat && !origin.chat && crate::chat::can(&host.store, &session) {
        let (h, s) = (host.clone(), session.clone());
        let asks = tokio::task::spawn_blocking(move || crate::chat::trust::asks_first(&h.store, &s)).await;
        origin.chat = !asks.unwrap_or(true);
    }
    // Before the launch, which already asks whether this is the assistant.
    let change = host.sessions.begin_change(session.id)?;
    record::insert(&host.store, &session, &origin)?;
    let rt = host.sessions.get_or_create(session.id, session.tool, Size::clamped(p.cols, p.rows));
    let launch_session = session.clone();
    let prompt = p.initial_prompt.clone();
    let resume = origin.import.is_some();
    launch(&host, &rt, &change, resume, move |host, rt, overlay| {
        run::start(
            host,
            rt,
            run::Launch {
                session: &launch_session,
                resume,
                initial_prompt: prompt.as_deref(),
                chat: origin.chat,
                ask_first: crate::prefs::ask_first(&host.store),
            },
            overlay,
        )
    })
    .await;
    if resume {
        // The person (or the import, called off meanwhile) may stop it from here on.
        drop(change);
        if let Err(message) = resumed(&host, &rt).await {
            discard(&host, session.id).await?;
            return Err(RpcError::new(codes::UNSUPPORTED, message));
        }
        let seq = rt.lock().run_seq;
        tokio::spawn(watch_resume(host.clone(), rt.clone(), seq, session.tool, 0));
    }
    host.bus.changed(&[topic::SESSIONS]);
    Ok(info(&host, record::get(&host.store, session.id)?))
}

/// How long an imported conversation may take to show that it opened; a slow one counts as open.
const RESUMED: Duration = Duration::from_secs(6);

/// Wait until the CLI of a first run that resumes shows its input (or asks the person something);
/// `Err` with the reason when it did not start, refused the conversation or ended.
async fn resumed(host: &Host, rt: &Rt) -> Result<(), String> {
    let deadline = Instant::now() + RESUMED;
    loop {
        let chat;
        {
            let st = rt.lock();
            if let Some((_, message)) = &st.error {
                return Err(message.clone());
            }
            // What a chat's CLI complains about is not on a screen.
            let text = match &st.chat {
                Some(chat) => chat.complaint(),
                None => st.screen.text(RESUME_SCROLLBACK).unwrap_or_default(),
            };
            if !st.run_active() || attention::resume_failures(rt.tool, &text) > 0 {
                let said =
                    text.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or("이유를 알리지 않고 끝났어요");
                let said: String = said.chars().take(200).collect();
                return Err(format!("{}에서 이 대화를 열지 못했어요: {said}", rt.tool.label()));
            }
            chat = st.chatting().map(|c| c.ready());
        }
        let asks = host.sessions.live(host, rt.id).is_some_and(|l| l.attention.is_some());
        let ready = chat.unwrap_or_else(|| host.sessions.ready_for_input(rt.id));
        if asks || ready || Instant::now() >= deadline {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}

/// Take back a session that was only just made: end its run and leave nothing of it.
pub(crate) async fn discard(host: &Arc<Host>, id: SessionId) -> Result<(), RpcError> {
    if let Some(rt) = host.sessions.get(id)
        && let Some(out) = stop::stop(&rt, Duration::ZERO).await
        && !out.leftovers.is_empty()
    {
        rt.lock().leftovers = out.leftovers;
        return Err(RpcError::new(codes::BUSY, "실행의 프로세스가 남아 있어 세션을 지우지 못했어요"));
    }
    host.sessions.forget(id);
    record::delete(&host.store, id)?;
    host.bus.changed(&[topic::SESSIONS]);
    Ok(())
}

/// Start a run on a blocking thread; a failure becomes the session's visible error.
async fn launch<F>(host: &Arc<Host>, rt: &Arc<Rt>, change: &Arc<SessionChange>, resume: bool, f: F)
where
    F: FnOnce(&Arc<Host>, &Arc<Rt>, &EnvOverlay) -> Result<(), run::StartError> + Send + 'static,
{
    let (h, r, change) = (host.clone(), rt.clone(), change.clone());
    let result = tokio::task::spawn_blocking(move || {
        // A blocking spawn can outlive the caller's future.
        let _change = change;
        let overlay = h.sessions.overlay(&h);
        f(&h, &r, &overlay)
    })
    .await
    .unwrap_or_else(|e| Err((StartErrorKind::SpawnFailed, format!("실행 준비 중 오류: {e}"))));
    if let Err((kind, message)) = result {
        tracing::warn!(session = %rt.id, ?kind, "start failed: {message}");
        let mut st = rt.lock();
        if !st.run_active() {
            st.resume_requested = resume;
            st.phase = Phase::Exited;
            st.error = Some((kind, message));
            st.screen.checkpoint_if_new();
            st.release_screen();
        }
    }
    host.sessions.wake();
}

async fn attach(ctx: Ctx, p: Attach, observed: bool) -> Result<SessionLive, RpcError> {
    let stored = record::get(&ctx.host.store, p.id)?;
    let host = ctx.host.clone();
    let client = ctx.client.clone();
    let rt = host.sessions.get_or_create(p.id, stored.session.tool, Size::clamped(p.cols, p.rows));
    let live = tokio::task::spawn_blocking(move || {
        let mut st = rt.lock();
        st.screen.restore().map_err(RpcError::internal)?;
        if p.interactive && st.owner.is_none() {
            st.owner = Some(client.id);
        }
        // Snapshot and registration happen under one lock: the client receives exactly the
        // state before the next chunk of output, then that chunk.
        st.attached.retain(|a| a.client.id != client.id);
        let input_run =
            st.run.as_ref().map(|r| if observed { r.identity } else { client.bind_legacy_input(p.id, r.identity) });
        st.attached.push(Attachment {
            client: client.clone(),
            interactive: p.interactive,
            viewing: false,
            input_run,
            observed,
        });
        // The snapshot below supersedes output this client may have lost.
        client.clear_lag(rt.id);
        if st.may_control(client.id) && p.interactive {
            resize(&mut st, Size::clamped(p.cols, p.rows));
        }
        let snap = st.screen.model_mut().snapshot();
        for f in Frame::output_chunks(rt.id, &snap) {
            client.send(f);
        }
        if observed && client.lagging().contains(&rt.id) {
            return Err(RpcError::new(codes::BUSY, "터미널 화면을 다시 받고 있어요"));
        }
        Ok::<_, RpcError>(st.live(rt.id, &host.bus, Instant::now()))
    })
    .await
    .map_err(RpcError::internal)??;
    ctx.host.sessions.wake();
    Ok(live)
}

/// Send a fresh snapshot of every session whose output a client lost by falling behind (see
/// `Client::send`). Under each session's lock, so the snapshot sits exactly between the output
/// that was dropped and the output that follows.
pub fn resync(host: &Arc<Host>, client: &Arc<Client>) {
    for id in client.lagging() {
        let Some(rt) = host.sessions.get(id) else {
            client.clear_lag(id);
            continue;
        };
        let mut st = rt.lock();
        client.clear_lag(id);
        if st.attachment(client.id).is_none() {
            continue;
        }
        let snap = st.screen.model_mut().snapshot();
        for f in Frame::output_chunks(id, &snap) {
            if !client.send(f) {
                return;
            }
        }
    }
}

fn detach(rt: &Rt, client: ClientId) {
    let mut st = rt.lock();
    st.attached.retain(|a| a.client.id != client);
    if st.owner == Some(client) {
        st.owner = None;
    }
    st.release_screen();
}

fn resize(st: &mut rt::RtState, size: Size) {
    if st.screen.size() == size {
        return;
    }
    st.screen.resize(size);
    if let Some(run) = &st.run
        && let Err(e) = pty::resize(&run.master, size.cols, size.rows)
    {
        tracing::debug!("resize failed: {e}");
    }
}

async fn restart(ctx: Ctx, p: Restart) -> Result<SessionInfo, RpcError> {
    restart_session(ctx.host.clone(), p).await
}

/// `sessions.restart` for other host features (session refresh): same session, new run.
pub async fn restart_session(host: Arc<Host>, p: Restart) -> Result<SessionInfo, RpcError> {
    restart_expected(host, p, None).await
}

fn run_changed() -> RpcError {
    RpcError::new(codes::BUSY, "실행 상태가 바뀌었어요. 현재 세션을 확인하고 다시 선택해 주세요")
}

pub(crate) async fn restart_expected(
    host: Arc<Host>,
    p: Restart,
    expected: Option<ExpectedRun>,
) -> Result<SessionInfo, RpcError> {
    let change = host.sessions.begin_change(p.id)?;
    survivors::reject(&host, p.id)?;
    let stored = record::get(&host.store, p.id)?;
    let mut session = stored.session;
    if session.archived {
        return Err(RpcError::new(codes::BUSY, "보관한 세션이에요. 보관을 해제한 뒤 실행해 주세요"));
    }
    if let Some(device) = &session.origin_device {
        return Err(RpcError::new(
            codes::UNSUPPORTED,
            format!("{device}에서 동기화한 기록이라 여기서 다시 시작하거나 재개할 수 없어요"),
        ));
    }
    if p.resume && session.tool.is_agent() {
        let (store, s) = (host.clone(), session.clone());
        let saved = tokio::task::spawn_blocking(move || crate::records::conversation_saved(&store.store, &s))
            .await
            .unwrap_or(false);
        if !saved {
            return Err(RpcError::new(
                codes::UNSUPPORTED,
                "저장된 대화가 없어 같은 대화를 재개할 수 없어요. 새 대화로 시작하세요",
            ));
        }
    }
    if !std::path::Path::new(&session.cwd).is_dir() {
        return Err(RpcError::invalid(format!("작업 폴더를 찾을 수 없어요: {}", session.cwd)));
    }
    let size = Size::clamped(p.cols, p.rows);
    let rt = host.sessions.get_or_create(session.id, session.tool, size);
    if let Some(expected) = expected {
        let matches = match expected {
            ExpectedRun::Running(run) => rt.lock().run.as_ref().is_some_and(|r| r.identity == run),
            ExpectedRun::Ended { ended_at, last_run } => {
                let ended = {
                    let st = rt.lock();
                    !st.run_active() && st.last_run == last_run
                };
                ended && record::get(&host.store, p.id)?.session.ended_at == ended_at
            }
        };
        if !matches {
            return Err(run_changed());
        }
    }
    if let Some(out) = stop::stop(&rt, STOP_GRACE).await
        && !out.leftovers.is_empty()
    {
        rt.lock().leftovers = out.leftovers;
        host.sessions.wake();
        return Err(RpcError::new(codes::BUSY, "이전 실행의 프로세스가 남아 있어요"));
    }
    if rt.lock().run_active() {
        return Err(RpcError::new(codes::BUSY, "이전 실행이 아직 끝나지 않았어요"));
    }
    if !p.resume && session.tool.is_agent() {
        crate::records::finish_conversation(&host, p.id).await?;
        // A new conversation in the same session: Claude gets a fresh id, Codex is rediscovered.
        session.provider_conv_id = (session.tool == Tool::Claude).then(|| Uuid::new_v4().to_string());
    }
    {
        // The previous output stays: the new run starts below a separator line, with the
        // terminal's modes (not its content) reset, here and in every attached client.
        let what = match (session.tool.is_agent(), p.resume) {
            (true, true) => "같은 대화 재개",
            (true, false) => "새 대화",
            (false, _) => "새로 실행",
        };
        let mut st = rt.lock();
        st.screen.restore().map_err(RpcError::internal)?;
        let mut out = Vec::new();
        if st.screen.model().mode().contains(alacritty_terminal::term::TermMode::ALT_SCREEN) {
            // Back on the primary screen, at its own cursor.
            out.extend(st.screen.model_mut().advance(b"\x1b[?1049l").forward);
        }
        let at = (st.screen.model().cursor_row(), st.screen.model().cursor_col());
        out.extend(st.screen.model_mut().advance(&separator(what, chrono::Local::now(), at)).forward);
        st.screen.changed();
        st.attached.retain(|a| Frame::output_chunks(rt.id, &out).all(|f| a.client.send(f)));
        resize(&mut st, size);
        st.unread = false;
        st.bell_at = None;
        st.leftovers.clear();
    }
    let resume = p.resume && session.tool.is_agent();
    let chat = crate::chat::wanted(&host.store, &session);
    let tool = session.tool;
    let failures_before =
        attention::resume_failures(tool, &rt.lock().screen.text(RESUME_SCROLLBACK).map_err(RpcError::internal)?);
    launch(&host, &rt, &change, resume, move |host, rt, overlay| {
        run::start(
            host,
            rt,
            run::Launch {
                session: &session,
                resume,
                initial_prompt: None,
                chat,
                ask_first: crate::prefs::ask_first(&host.store),
            },
            overlay,
        )
    })
    .await;
    // Another host may have acquired the SQLite start transaction after our preflight.
    if rt.lock().error.is_some() {
        survivors::reject(&host, p.id)?;
    }
    if resume {
        let seq = rt.lock().run_seq;
        tokio::spawn(watch_resume(host.clone(), rt.clone(), seq, tool, failures_before));
    }
    host.bus.changed(&[topic::SESSIONS]);
    Ok(info(&host, record::get(&host.store, p.id)?))
}

/// `sessions.stop`, also for other host features. Success means the cleanup finished (what
/// survived it is on the session as leftovers), so the session can be archived next. Nothing to
/// do when it does not run.
pub async fn stop_session(host: &Arc<Host>, id: SessionId, force: bool) -> Result<(), RpcError> {
    stop_expected(host, id, force, None, AfterStop::Keep).await
}

pub(crate) async fn stop_expected(
    host: &Arc<Host>,
    id: SessionId,
    force: bool,
    expected: Option<RunIdentity>,
    after: AfterStop,
) -> Result<(), RpcError> {
    let _change = host.sessions.begin_change(id)?;
    survivors::reject(host, id)?;
    let Some(rt) = host.sessions.get(id) else { return if expected.is_some() { Err(run_changed()) } else { Ok(()) } };
    if expected.is_some_and(|run| rt.lock().run.as_ref().is_none_or(|r| r.identity != run)) {
        return Err(run_changed());
    }
    let grace = if force { Duration::ZERO } else { STOP_GRACE };
    if let Some(out) = stop::stop(&rt, grace).await {
        if !out.leftovers.is_empty() {
            tracing::warn!(session = %rt.id, leftovers = ?out.leftovers, "processes survived the stop");
        }
        rt.lock().leftovers = out.leftovers;
        host.sessions.wake();
    }
    let st = rt.lock();
    if let Some(error) = &st.end_record_error {
        return Err(RpcError::internal(error));
    }
    if st.run_active() {
        return Err(RpcError::new(codes::BUSY, "이전 실행이 아직 끝나지 않았어요"));
    }
    if after != AfterStop::Keep && !st.leftovers.is_empty() {
        return Err(RpcError::new(codes::BUSY, "실행 중인 프로세스가 남아 있어요. 종료 상태를 확인해 주세요"));
    }
    drop(st);
    match after {
        AfterStop::Keep => return Ok(()),
        AfterStop::Hide => record::set_flag(&host.store, id, record::Flag::Hidden, true)?,
        AfterStop::Archive => {
            record::set_flag(&host.store, id, record::Flag::Archived, true)?;
            host.assistant.forget_sent(id);
        }
    }
    host.bus.changed(&[topic::SESSIONS]);
    Ok(())
}

/// `sessions.update`, also for other host features. Archiving is refused while something of the
/// run is left.
pub fn update_session(host: &Host, u: SessionUpdate) -> Result<Session, RpcError> {
    let _change =
        (u.archived.is_some() || u.clear_interrupted).then(|| host.sessions.begin_change(u.id)).transpose()?;
    record::get(&host.store, u.id)?;
    if u.archived == Some(true) || u.clear_interrupted {
        survivors::reject(host, u.id)?;
    }
    if u.archived == Some(true)
        && host.sessions.get(u.id).is_some_and(|rt| {
            let st = rt.lock();
            st.run_active() || !st.leftovers.is_empty()
        })
    {
        return Err(RpcError::new(codes::BUSY, "실행이 남아 있어 보관하지 않았어요. 종료 상태를 확인해 주세요."));
    }
    if let Some(title) = &u.title {
        let title = live::visible(title);
        let title = title.trim();
        if title.is_empty() {
            return Err(RpcError::invalid("이름을 비워 둘 수 없어요"));
        }
        let title: String = title.chars().take(200).collect();
        record::set_user_title(&host.store, u.id, &title)?;
    }
    if let Some(h) = u.hidden {
        record::set_flag(&host.store, u.id, record::Flag::Hidden, h)?;
    }
    if let Some(a) = u.archived {
        record::set_flag(&host.store, u.id, record::Flag::Archived, a)?;
        if a {
            host.assistant.forget_sent(u.id);
        }
    }
    if u.clear_interrupted && host.sessions.get(u.id).is_none_or(|rt| !rt.lock().run_active()) {
        record::set_flag(&host.store, u.id, record::Flag::WasRunning, false)?;
    }
    if u.mark_read
        && let Some(rt) = host.sessions.get(u.id)
    {
        let mut st = rt.lock();
        st.unread = false;
        st.bell_at = None;
        drop(st);
        host.sessions.wake();
    }
    if u.title.is_some() || u.hidden.is_some() || u.archived.is_some() || u.clear_interrupted {
        host.bus.changed(&[topic::SESSIONS]);
    }
    Ok(info(host, record::get(&host.store, u.id)?).session)
}

/// Called once after the host starts (spawn background tasks here).
pub fn boot(host: &Arc<Host>) {
    env::start_capture();
    link_runwick_command();
    match record::interrupted_ids(&host.store) {
        Ok(ids) if !ids.is_empty() => {
            // Started again only once a window shows them (`Session::continues`).
            tracing::info!(count = ids.len(), "sessions were running before the host stopped");
        }
        Ok(_) => {}
        Err(e) => tracing::warn!("cannot read sessions: {e}"),
    }
    if let Err(e) = survivors::recover(host) {
        tracing::warn!("cannot read surviving session processes: {e}");
    }
    tokio::spawn(live::run(host.clone()));
}

/// `<RUNWICK_HOME>/bin/runwick` → this executable, so agents in managed terminals can call it.
fn link_runwick_command() {
    let Ok(exe) = std::env::current_exe() else { return };
    let _ = std::fs::create_dir_all(runwick_core::paths::bin_dir());
    let link = runwick_core::paths::bin_dir().join("runwick");
    if let Err(e) = link_command(&exe, &link) {
        tracing::warn!("cannot link {}: {e}", link.display());
    }
}

fn link_command(exe: &std::path::Path, link: &std::path::Path) -> std::io::Result<()> {
    if std::fs::read_link(link).is_ok_and(|t| t == exe) {
        return Ok(());
    }
    // On a device this executable is installed at that very place: a link would delete it.
    let installed_there = std::fs::symlink_metadata(link).is_ok_and(|m| m.is_file())
        && matches!((link.canonicalize(), exe.canonicalize()), (Ok(a), Ok(b)) if a == b);
    if installed_there {
        return Ok(());
    }
    let _ = std::fs::remove_file(link);
    std::os::unix::fs::symlink(exe, link)
}

/// Legacy input has no run on the wire. A stale sender must reconnect and observe the new screen.
pub fn on_input(host: &Arc<Host>, client: &Arc<Client>, session: Uuid, data: Vec<u8>) -> bool {
    queue_window_input(host, client, session, None, data)
}

pub fn on_run_input(host: &Arc<Host>, client: &Arc<Client>, session: Uuid, run: RunIdentity, data: Vec<u8>) {
    queue_window_input(host, client, session, Some(run), data);
}

/// True when an old client needs its automatic reconnect path.
fn queue_window_input(
    host: &Arc<Host>,
    client: &Arc<Client>,
    session: Uuid,
    run: Option<RunIdentity>,
    data: Vec<u8>,
) -> bool {
    let Some(rt) = host.sessions.get(session) else { return false };
    let mut st = rt.lock();
    let Some(a) = st.attachment(client.id) else { return false };
    if !client.is_interactive()
        || !a.interactive
        || a.observed != run.is_some()
        || !st.may_control(client.id)
        || data.is_empty()
    {
        return false;
    }
    let Some(current) = st.run.as_ref().filter(|r| !r.chat) else { return false };
    if run.is_none() && a.input_run != Some(current.identity) {
        return true;
    }
    let Some(input_run) = a.input_run else { return false };
    if run.is_some_and(|r| r != input_run) {
        return false;
    }
    if current.identity != input_run {
        return false;
    }
    let typed = rt::typed_line_after(st.typed_line, &data);
    let focus = rt::focus_report(&data);
    if current.input.send(draft::Input::Window { client: client.id, run: input_run, data }).is_ok() {
        st.owner = Some(client.id);
        // Reserve the input line at queue time: delegated Enter must not race a person's pending key.
        let now = Instant::now();
        st.last_input = Some(now);
        if !focus {
            st.last_input_but_focus = Some(now);
        }
        st.typed_line = typed;
        st.bell_at = None;
    }
    drop(st);
    host.sessions.wake();
    false
}

/// A client disconnected: drop its attachments and input ownership.
pub fn on_client_gone(host: &Arc<Host>, client: ClientId) {
    for rt in host.sessions.all() {
        detach(&rt, client);
    }
    host.sessions.wake();
}

/// Stop every managed run (used by "작업까지 종료").
/// Lines above the screen read when checking a resumed run's answer.
const RESUME_SCROLLBACK: usize = 200;

/// After `--resume`, the CLI may still say there is nothing to continue (the transcript went
/// away). A new such answer (earlier output stays on screen, so earlier ones are counted out)
/// becomes the session's start error: "cannot resume", never a silent exit.
async fn watch_resume(host: Arc<Host>, rt: Arc<Rt>, seq: u64, tool: Tool, before: usize) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let mut st = rt.lock();
        if st.run_seq != seq {
            return;
        }
        if st.screen.text(RESUME_SCROLLBACK).is_ok_and(|text| attention::resume_failures(tool, &text) > before) {
            if st.error.is_none() {
                let msg = "저장된 대화를 찾지 못해 재개하지 못했어요. 새 대화로 시작하세요";
                st.resume_requested = true;
                st.error = Some((StartErrorKind::NotResumable, msg.into()));
            }
            drop(st);
            host.sessions.wake();
            return;
        }
        if st.run.is_none() {
            return;
        }
    }
}

/// Only sessions whose processes all ended count as stopped; survivors are listed by name.
pub async fn stop_all(host: &Arc<Host>) -> ShutdownReport {
    let running: Vec<Arc<Rt>> = host.sessions.all().into_iter().filter(|rt| run::is_running(rt)).collect();
    let tasks: Vec<_> =
        running.into_iter().map(|rt| tokio::spawn(async move { (rt.id, stop::stop(&rt, STOP_GRACE).await) })).collect();
    let mut report = ShutdownReport::default();
    for task in tasks {
        let Ok((id, Some(out))) = task.await else { continue };
        if !out.leftovers.is_empty() {
            report.leftovers.push(Leftover { session: id, processes: out.leftovers });
        } else {
            report.stopped.push(id);
            if out.killed {
                report.killed.push(id);
            }
        }
    }
    report
}

/// The host goes away with these runs stopped for it, not one by one: the next host treats them like
/// runs that were cut off, so their conversations go on (`Session::continues`). The last thing before
/// the host ends; a window still connected would continue them here.
pub fn keep_for_next_start(host: &Host, stopped: &[SessionId]) {
    if let Err(e) = record::mark_stopped_with_host(&host.store, stopped) {
        tracing::warn!("cannot remember the sessions that ran: {e}");
    }
}

/// Bytes that end the previous run's terminal state without erasing its output: reset modes,
/// pen, scroll region and character sets (the last two move the cursor home, so it is put back
/// at `cursor` (row, column)), then a dim "── 새로 실행 · 14:02 ──" on a line of its own.
fn separator(what: &str, now: chrono::DateTime<chrono::Local>, cursor: (usize, usize)) -> Vec<u8> {
    let modes = "\x1b[r\x1b[?6l\x1b[0m\x1b(B\x1b)B\x1b[?25h\x1b[?7h\x1b[4l\x1b[?1l\x1b>\x1b[0 q\
                 \x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1004l\x1b[?1005l\x1b[?1006l\x1b[?2004l";
    let (row, col) = cursor;
    let newline = if col > 0 { "\r\n" } else { "" };
    format!("{modes}\x1b[{};{}H{newline}\x1b[2m── {what} · {} ──\x1b[0m\r\n", row + 1, col + 1, now.format("%H:%M"))
        .into_bytes()
}

#[cfg(test)]
mod link_tests {
    use super::link_command;

    #[test]
    fn a_runwick_installed_where_the_command_belongs_is_not_replaced_by_a_link_to_itself() {
        let d = tempfile::tempdir().unwrap();
        let (app, bin) = (d.path().join("app"), d.path().join("bin"));
        std::fs::write(&app, "app").unwrap();
        std::fs::write(&bin, "device").unwrap();
        // A device: the app copied Runwick to that very place, also reached by another spelling.
        link_command(&bin, &bin).unwrap();
        assert_eq!(std::fs::read_to_string(&bin).unwrap(), "device");
        let alias = d.path().join("alias");
        std::os::unix::fs::symlink(d.path(), &alias).unwrap();
        link_command(&alias.join("bin"), &bin).unwrap();
        assert_eq!(std::fs::read_to_string(&bin).unwrap(), "device");
        // An app elsewhere: the command follows it.
        link_command(&app, &bin).unwrap();
        assert_eq!(std::fs::read_link(&bin).unwrap(), app);
        link_command(&app, &bin).unwrap();
        assert_eq!(std::fs::read_to_string(&bin).unwrap(), "app");
    }
}
