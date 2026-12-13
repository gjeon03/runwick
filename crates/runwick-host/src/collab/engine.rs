//! Delivery and tracking of delegated work.
//!
//! While any request is open the loop looks at each one about once a second; with none open it
//! sleeps until a request changes (no idle wake-ups).
//!
//! - **Delivery** (queued → delivered): only when the worker's CLI is running and quiet, shows
//!   no prompt for the person, nobody typed into it just now, a person is not talking to it
//!   directly, its parent is not held, earlier requests to it are finished, and — for work an
//!   agent assigned — the automatic assignment limit has room ([`in_use`]). The text goes in as
//!   a bracketed paste, then Enter, with these checks again at the last moment ([`type_whole`]):
//!   refused there, nothing is typed; a text that needs bracketed paste waits for a CLI that has
//!   it; a question or the person's typing before Enter leaves the text in the input line, and
//!   the request with the person.
//! - **Tracking**: output that keeps coming after the delivery means the worker took it
//!   (running); a recognised prompt means it needs the person; the conversation record's turn
//!   end — or, without one, a quiet screen after running — means it answered (done). No
//!   response within a timeout is "전달 확인 필요" (uncertain) and is never re-sent.
//! - A worker whose process ended before answering fails the request; what it changed stays.

use super::{changes, db, guidance};
use crate::host::Host;
use crate::sessions::Untyped;
use runwick_core::Ts;
use runwick_core::api::collab::{ReqStatus, Request, RequestId, Source, Via};
use runwick_core::api::sessions::{AttentionKind, Phase, SessionId, SessionLive, Tool};
use runwick_core::api::timeline::{EventKind, EventLink, NewEvent};
use runwick_core::rpc::topic;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Timings of delivery and tracking (tests use shorter ones).
#[derive(Debug, Clone)]
pub struct Timing {
    pub tick: Duration,
    /// Output must still be coming this long after a typed delivery to count as taken.
    pub confirm_typed: Duration,
    /// The same for a first prompt given at launch (the CLI draws its start screen first).
    pub confirm_launch: Duration,
    pub uncertain_typed: Duration,
    pub uncertain_launch: Duration,
    /// A running worker quiet this long (without a recognised prompt) has answered.
    pub quiet_done: Duration,
    /// Deliver only after the worker has been quiet this long.
    pub ready_quiet: Duration,
    /// Deliver only when the person has not typed into the worker for this long.
    pub human_quiet: Duration,
    /// `--now` stops a worker's answer only when the person has not typed into it for this long.
    pub interrupt_quiet: Duration,
    /// A line the person left unsent this long is shown as "사람이 입력 중이라 대기".
    pub typed_line_notice: Duration,
    pub enter_delay: Duration,
    /// After a worker answered, how long `wait` gives its conversation record to catch up.
    pub answer_grace: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            tick: Duration::from_secs(1),
            confirm_typed: Duration::from_secs(2),
            confirm_launch: Duration::from_secs(6),
            uncertain_typed: Duration::from_secs(45),
            uncertain_launch: Duration::from_secs(120),
            quiet_done: Duration::from_secs(10),
            ready_quiet: Duration::from_millis(1500),
            human_quiet: Duration::from_secs(5),
            interrupt_quiet: Duration::from_secs(60),
            typed_line_notice: Duration::from_secs(120),
            enter_delay: Duration::from_millis(150),
            answer_grace: Duration::from_secs(8),
        }
    }
}

pub struct Runtime {
    pub timing: Timing,
    wake: tokio::sync::Notify,
    /// Bumped on every change; `collab.wait` watches it.
    version: tokio::sync::watch::Sender<u64>,
    /// Requests whose worker was already asked to stop its current answer (`--now`).
    interrupted: Mutex<HashSet<uuid::Uuid>>,
    /// Requests whose text was typed without Enter: it stands in the worker's input line until the
    /// person sends or deletes it ([`deliver`]). In memory: after a restart the runs are gone.
    left_unsent: Mutex<HashSet<RequestId>>,
    /// Serialises "is a slot free?" with starting the worker.
    pub assign: tokio::sync::Mutex<()>,
}

impl Runtime {
    fn new(timing: Timing) -> Self {
        Self {
            timing,
            wake: tokio::sync::Notify::new(),
            version: tokio::sync::watch::channel(0).0,
            interrupted: Mutex::new(HashSet::new()),
            left_unsent: Mutex::new(HashSet::new()),
            assign: tokio::sync::Mutex::new(()),
        }
    }

    /// Something changed: look again now and tell waiters.
    pub fn poke(&self) {
        self.wake.notify_one();
        self.version.send_modify(|v| *v += 1);
    }

    pub fn subscribe(&self) -> tokio::sync::watch::Receiver<u64> {
        self.version.subscribe()
    }

    fn left_unsent(&self) -> std::sync::MutexGuard<'_, HashSet<RequestId>> {
        self.left_unsent.lock().unwrap_or_else(|e| e.into_inner())
    }
}

static RUNTIMES: Mutex<Vec<(usize, Arc<Runtime>)>> = Mutex::new(Vec::new());

/// The collaboration runtime of this host (one per host instance).
pub fn of(host: &Arc<Host>) -> Arc<Runtime> {
    install(host, Timing::default())
}

/// Create the runtime with `timing` unless it exists already.
pub fn install(host: &Arc<Host>, timing: Timing) -> Arc<Runtime> {
    let key = Arc::as_ptr(host) as usize;
    let mut all = RUNTIMES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, r)) = all.iter().find(|(k, _)| *k == key) {
        return r.clone();
    }
    let r = Arc::new(Runtime::new(timing));
    all.push((key, r.clone()));
    r
}

pub async fn run(host: Arc<Host>, rt: Arc<Runtime>) {
    loop {
        let any_open = tick(&host, &rt).await;
        if any_open {
            tokio::select! {
                _ = tokio::time::sleep(rt.timing.tick) => {}
                _ = rt.wake.notified() => {}
            }
        } else {
            rt.wake.notified().await;
        }
    }
}

fn after(ts: Ts, d: Duration) -> Ts {
    ts + chrono::Duration::from_std(d).unwrap_or_else(|_| chrono::Duration::seconds(0))
}

fn elapsed(since: Ts, now: Ts) -> Duration {
    (now - since).to_std().unwrap_or_default()
}

pub fn worker_cwd(host: &Host, worker: SessionId) -> Option<PathBuf> {
    crate::sessions::session_record(&host.store, worker).ok().map(|s| PathBuf::from(s.cwd))
}

/// Look at every open request once. Returns whether any request is open.
async fn tick(host: &Arc<Host>, rt: &Runtime) -> bool {
    // Deliveries and new delegations decide on free slots one at a time. The lock comes before
    // the read: a request must not be judged by a parent or a hold that changed meanwhile.
    let _assign = rt.assign.lock().await;
    let open = match db::open(&host.store) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!("collab: cannot read requests: {}", e.message);
            return true;
        }
    };
    rt.left_unsent().retain(|id| open.iter().any(|r| r.id == *id));
    if open.is_empty() {
        return false;
    }
    let ctx = Ctx {
        limit: guidance::load(&host.store).auto_limit as usize,
        held: db::held_parents(&host.store).unwrap_or_default().into_iter().collect(),
        direct: super::live_direct(host).unwrap_or_default().into_iter().collect(),
        busy: busy_agents(host),
        // Unreadable means nobody is allowed: they wait like the others until it is readable.
        over_limit: db::over_limit(&host.store).unwrap_or_default(),
    };
    let mut slots = slot_workers(&open);
    let working = folders_at_work(host);
    let mut first_in_line: HashSet<SessionId> = HashSet::new();
    let mut changed = false;
    for mut r in open {
        let before = (r.status, r.reason.clone());
        let was_open = r.status.holds_slot();
        let live = host.sessions.live(host, r.worker_id);
        if r.status == ReqStatus::Queued {
            let first = first_in_line.insert(r.worker_id);
            match wait_reason(host, rt, &r, live.as_ref(), first, &slots, &ctx) {
                Some(reason) => r.reason = Some(reason),
                None => {
                    deliver(host, rt, &mut r).await;
                    if r.status.holds_slot() {
                        slots.insert(r.worker_id);
                    }
                }
            }
        } else {
            track(host, rt, &mut r, live.as_ref());
        }
        let shared = (was_open || r.status.holds_slot())
            && !r.result.as_ref().is_some_and(|x| x.shared_folder)
            && shares_folder(host, &r, &working);
        if shared {
            r.result.get_or_insert_with(Default::default).shared_folder = true;
        }
        if shared || (r.status, &r.reason) != (before.0, &before.1) {
            let now = runwick_core::now();
            r.updated_at = now;
            if !r.status.is_open() {
                r.finished_at = Some(now);
                finalize(host, &mut r).await;
            }
            if let Err(e) = db::save(&host.store, &r) {
                tracing::warn!("collab: cannot save request: {}", e.message);
            }
            changed = true;
        }
    }
    if changed {
        host.bus.changed(&[topic::COLLAB]);
        rt.version.send_modify(|v| *v += 1);
    }
    true
}

struct Ctx {
    limit: usize,
    held: HashSet<SessionId>,
    direct: HashSet<SessionId>,
    busy: HashSet<SessionId>,
    /// Requests the person allowed to pass the limit, each one only itself.
    over_limit: HashSet<RequestId>,
}

/// Agent CLI runs observed responding right now, whoever gave them their turn (a person typing
/// directly included). Runs a CLI starts on its own (built-in subagents) cannot be observed.
pub fn busy_agents(host: &Arc<Host>) -> HashSet<SessionId> {
    host.sessions
        .running_ids()
        .into_iter()
        .filter(|id| host.sessions.live(host, *id).is_some_and(|l| l.busy))
        .filter(|id| crate::sessions::session_record(&host.store, *id).is_ok_and(|s| s.tool.is_agent()))
        .collect()
}

/// Runs counted against the automatic assignment limit for new work from `asker`: workers
/// holding an assignment slot plus other agent runs observed responding. The asking session is
/// not counted — it waits for its workers, and counting it could keep them from ever starting.
pub fn in_use(slots: &HashSet<SessionId>, busy: &HashSet<SessionId>, asker: Option<SessionId>) -> usize {
    slots.union(busy).filter(|id| Some(**id) != asker).count()
}

/// Workers holding an assignment slot (delivered, running, needs input or uncertain).
pub fn slot_workers(open: &[Request]) -> HashSet<SessionId> {
    open.iter().filter(|r| r.status.holds_slot()).map(|r| r.worker_id).collect()
}

/// Runs observed working right now (any tool) and their folders.
fn folders_at_work(host: &Arc<Host>) -> Vec<(SessionId, PathBuf)> {
    host.sessions
        .running_ids()
        .into_iter()
        .filter(|id| host.sessions.live(host, *id).is_some_and(|l| l.busy))
        .filter_map(|id| worker_cwd(host, id).map(|cwd| (id, cwd)))
        .collect()
}

/// Another run works in the worker's folder (or a folder inside it, or around it), so files
/// read from the folder may be its changes too. The session that asked for the work is not
/// counted: it waits for the worker (its spinner is output too) and knows what it changed.
fn shares_folder(host: &Host, r: &Request, working: &[(SessionId, PathBuf)]) -> bool {
    let Some(mine) = worker_cwd(host, r.worker_id) else {
        return false;
    };
    working.iter().any(|(id, cwd)| {
        *id != r.worker_id && Some(*id) != r.parent_id && (cwd.starts_with(&mine) || mine.starts_with(cwd))
    })
}

/// What keeps text from being typed into a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Blocked {
    NotRunning,
    Starting,
    /// An approval, a choice or a sign-in is on the screen: Enter could answer it.
    Asks,
    PersonTypes,
    /// The person typed a line and did not send it.
    UnsentLine,
    Works,
    /// A program the shell runs has the terminal.
    Job,
    /// The screen does not show the CLI's own input prompt.
    NoPrompt,
}

/// Why no text may be typed into a session now (`None`: it may), the first reason in this order.
/// Text and Enter in the wrong place can answer a question for permission, so what the engine
/// delivers and what the assistant sends go by the same checks.
pub fn blocked(host: &Host, t: &Timing, id: SessionId, tool: Tool, live: Option<&SessionLive>) -> Option<Blocked> {
    let Some(l) = live else {
        return Some(Blocked::NotRunning);
    };
    match l.phase {
        Phase::Starting => return Some(Blocked::Starting),
        Phase::Exited | Phase::NotRunning => return Some(Blocked::NotRunning),
        Phase::Running => {}
    }
    // A bell alone is not a question; a dialog is.
    if l.attention.as_ref().is_some_and(|a| a.kind != AttentionKind::Notify) {
        return Some(Blocked::Asks);
    }
    if host.sessions.since_input(id).is_some_and(|d| d < t.human_quiet) {
        return Some(Blocked::PersonTypes);
    }
    // Never press Enter on a line the person typed and did not send.
    if host.sessions.typed_line(id) {
        return Some(Blocked::UnsentLine);
    }
    if !tool.is_agent() {
        return l.foreground_job.then_some(Blocked::Job);
    }
    let quiet = l.last_output_at.is_none_or(|o| elapsed(o, runwick_core::now()) >= t.ready_quiet);
    if l.busy || !quiet {
        return Some(Blocked::Works);
    }
    // Typed only where the CLI shows its own input prompt; any other screen (a dialog, a
    // program it runs, something unknown) waits for the person.
    (!host.sessions.ready_for_input(id)).then_some(Blocked::NoPrompt)
}

pub const INTERRUPT_SLOT_BUSY: &str = "이미 맡긴 일이 진행 중이라 안전하게 중단하고 전송할 수 없어요. 대기열에 추가하거나 현재 응답을 직접 멈춘 뒤 다시 보내 주세요";

/// Why a queued request cannot be delivered now (`None`: deliver it).
fn wait_reason(
    host: &Arc<Host>,
    rt: &Runtime,
    r: &Request,
    live: Option<&SessionLive>,
    first: bool,
    slots: &HashSet<SessionId>,
    ctx: &Ctx,
) -> Option<String> {
    if r.interrupt && slots.contains(&r.worker_id) {
        return Some(INTERRUPT_SLOT_BUSY.into());
    }
    if !first || slots.contains(&r.worker_id) {
        return Some("앞서 맡긴 일이 끝나면 전달해요".into());
    }
    if r.parent_id.is_some_and(|p| ctx.held.contains(&p)) {
        return Some("새 배정 보류 중이에요 · 배정을 재개하면 전달해요".into());
    }
    if ctx.direct.contains(&r.worker_id) {
        return Some("직접 조작 중이에요 · 다시 맡기면 전달해요".into());
    }
    // A shell shows no input prompt, and work is never typed into one.
    let no_prompt = (!r.tool.is_agent()).then_some(Blocked::NoPrompt);
    let blocked = blocked(host, &rt.timing, r.worker_id, r.tool, live).or(no_prompt);
    if let Some(why @ (Blocked::NotRunning | Blocked::Starting | Blocked::Asks)) = blocked {
        return Some(waits_for(host, rt, r, why));
    }
    // The person hears of the limit before what would pass by itself.
    let limited = r.source == Source::Agent && !ctx.over_limit.contains(&r.id);
    if limited && in_use(slots, &ctx.busy, r.parent_id) >= ctx.limit {
        return Some(limit_reason(ctx.limit));
    }
    blocked.map(|why| waits_for(host, rt, r, why))
}

/// What a queued request waits for while `why` keeps its text from being typed. A request sent
/// with `--now` asks its worker once to stop the answer it gives.
fn waits_for(host: &Host, rt: &Runtime, r: &Request, why: Blocked) -> String {
    let t = &rt.timing;
    let since_input = host.sessions.since_input(r.worker_id);
    match why {
        Blocked::NotRunning => "작업자가 실행 중이 아니에요 · 다시 실행하면 전달해요".into(),
        Blocked::Starting => "작업자 CLI가 시작되는 중이에요".into(),
        Blocked::Asks => "작업자가 답변을 기다려요 · CLI 화면에서 답해 주세요".into(),
        // After a while say plainly that a line was left unsent.
        Blocked::UnsentLine if since_input.is_none_or(|d| d >= t.typed_line_notice) => {
            "사람이 입력 중이라 대기 · 보내거나 지우거나 다시 맡기면 전달해요".into()
        }
        Blocked::PersonTypes | Blocked::UnsentLine => "사람이 입력하고 있어 잠시 기다려요".into(),
        // `--now` stops the answer only when nobody has typed into the worker for a while.
        Blocked::Works if r.interrupt && since_input.is_some_and(|d| d < t.interrupt_quiet) => {
            "사람이 쓰던 작업자라 응답을 멈추지 않고 기다려요".into()
        }
        Blocked::Works if r.interrupt => {
            let first_ask = rt.interrupted.lock().map(|mut s| s.insert(r.id)).unwrap_or(false);
            if first_ask {
                // Esc stops the current answer in Claude Code and Codex.
                host.sessions.type_into(r.worker_id, b"\x1b");
            }
            "현재 응답을 멈추도록 요청했어요 · 멈추면 전달해요".into()
        }
        Blocked::Works => "작업자가 응답 중이에요 · 끝나면 전달해요".into(),
        Blocked::Job | Blocked::NoPrompt => {
            "작업자 화면이 입력 대기 상태로 보이지 않아요 · CLI 화면을 확인해 주세요".into()
        }
    }
}

/// Why a text was not typed and sent ([`type_whole`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotTyped {
    /// Nothing was typed.
    Blocked(Blocked),
    /// Nothing was typed: the text has a line break or a tab, and the CLI takes no bracketed
    /// paste, so it would arrive changed.
    OneLineOnly,
    /// The text stands in the input line without Enter: a question came up or the person began to
    /// type after the paste, or the run ended.
    NoEnter(Untyped),
}

/// Whether `text` may be typed into session `id` now and arrives there as it is: [`blocked`], and
/// the screen of this very moment.
pub fn may_type(host: &Host, t: &Timing, id: SessionId, tool: Tool, text: &str) -> Result<(), NotTyped> {
    let live = host.sessions.live(host, id);
    if let Some(why) = blocked(host, t, id, tool, live.as_ref()) {
        return Err(NotTyped::Blocked(why));
    }
    host.sessions.takes_whole(id, text).map_err(nothing_typed)
}

fn nothing_typed(why: Untyped) -> NotTyped {
    match why {
        Untyped::NotRunning => NotTyped::Blocked(Blocked::NotRunning),
        Untyped::Asks => NotTyped::Blocked(Blocked::Asks),
        Untyped::PersonTypes => NotTyped::Blocked(Blocked::PersonTypes),
        Untyped::OneLineOnly => NotTyped::OneLineOnly,
    }
}

/// Type `text` into session `id` and press Enter, at the last moment: [`may_type`] right before
/// the paste, the paste whole and in one step with a fresh look at the screen, and Enter only if
/// nothing came up and nobody typed since. The engine delivers this way and the assistant types
/// this way: text and Enter in the wrong place answer a question for permission. The caller holds
/// [`Runtime::assign`], so that two texts never mix. Returns the time just before Enter.
pub async fn type_whole(host: &Host, t: &Timing, id: SessionId, tool: Tool, text: &str) -> Result<Ts, NotTyped> {
    may_type(host, t, id, tool, text)?;
    host.sessions.paste_whole(id, text).map_err(nothing_typed)?;
    tokio::time::sleep(t.enter_delay).await;
    let at = runwick_core::now();
    host.sessions.press_enter(id).map_err(NotTyped::NoEnter)?;
    Ok(at)
}

/// Why a request whose text went in without Enter waits.
const LEFT_IN_INPUT: &str = "전달할 글을 입력줄에 넣었지만 Enter는 누르지 않았어요 · CLI 화면에서 보내거나 지워 주세요";

/// Why automatic work waits for a slot.
pub fn limit_reason(limit: usize) -> String {
    format!("자동 배정 한도 {limit}개가 모두 쓰이고 있어요 · 진행 중인 일이 끝나면 전달해요")
}

/// Text typed into the worker: the task and, while guidance is on, how to hand back delegated
/// work. Claude reports with `runwick report`. Codex answers in its final message, which is read
/// from its record: reaching the host's socket from its sandbox needs the person's approval, and
/// asking for it at the end of every task would stop each delegation at an approval screen.
pub fn delivery_text(r: &Request, guidance_on: bool) -> String {
    let mut text = r.prompt.trim().to_string();
    if guidance_on && r.parent_id.is_some() {
        match r.tool {
            Tool::Claude => text.push_str(&format!(
                "\n\n(Runwick {} · 다른 세션이 맡긴 일이에요. 끝나면 `runwick report --summary \"...\"`로 결과를 남겨 주세요.)",
                r.receipt()
            )),
            Tool::Codex => text.push_str(&format!(
                "\n\n(Runwick {} · 다른 세션이 맡긴 일이에요. 끝나면 한 일, 바꾼 파일, 확인한 것, 남은 일을 최종 답변에 정리해 주세요. Runwick이 대화 기록에서 읽어 가요.)",
                r.receipt()
            )),
            Tool::Shell => {}
        }
    }
    text
}

/// Type a request's text into its worker. Git runs first, for the state of the folder, and what
/// the worker shows may change meanwhile: the checks come again at the last moment
/// ([`type_whole`]). Refused there, nothing is typed and the request waits on. Without Enter, the
/// text stands in the input line, the person decides, and it is never typed again.
async fn deliver(host: &Arc<Host>, rt: &Runtime, r: &mut Request) {
    let tree = if let Some(cwd) = worker_cwd(host, r.worker_id) {
        r.start_rev = changes::head(&cwd).await;
        changes::tree_state(&cwd, r.start_rev.as_deref()).await
    } else {
        r.start_rev = None;
        None
    };
    // A try that types nothing leaves its state here; the next try saves its own over it.
    if let Err(e) = db::save_start(&host.store, r, tree.as_ref()) {
        r.reason = Some(format!("전달 전 변경 상태를 저장하지 못했어요: {}", e.message));
        return;
    }
    let text = delivery_text(r, guidance::load(&host.store).guidance);
    match type_whole(host, &rt.timing, r.worker_id, r.tool, &text).await {
        Ok(_) => {
            r.status = ReqStatus::Delivered;
            r.reason = None;
            tracing::info!(request = %r.id, worker = %r.worker_id, "collab: delivered");
        }
        Err(NotTyped::Blocked(why)) => {
            r.reason = Some(waits_for(host, rt, r, why));
            return;
        }
        Err(NotTyped::OneLineOnly) => {
            r.reason = Some("작업자 CLI가 여러 줄을 그대로 받지 못해 기다려요 · CLI 화면을 확인해 주세요".into());
            return;
        }
        Err(NotTyped::NoEnter(why)) => {
            r.status = ReqStatus::NeedsInput;
            r.reason = Some(LEFT_IN_INPUT.into());
            rt.left_unsent().insert(r.id);
            tracing::info!(request = %r.id, worker = %r.worker_id, ?why, "collab: typed, Enter not pressed");
        }
    }
    r.via = Via::Typed;
    r.delivered_at = Some(runwick_core::now());
}

/// Why the worker waits, in words only: what its screen says stays on its screen (it is not
/// passed to the session that delegated, as text a program printed could pose as a request).
fn attention_reason(kind: AttentionKind) -> String {
    let what = match kind {
        AttentionKind::Approval => "승인 필요",
        AttentionKind::Auth => "인증·신뢰 확인 필요",
        AttentionKind::Notify => "확인 필요",
        AttentionKind::Choice => return runwick_core::api::activity::CHOICE_NEEDED.into(),
    };
    format!("{what} · CLI 화면에서 답해 주세요")
}

/// Whether the conversation record says that a turn ended after `since`.
fn turn_ended_after(host: &Host, id: SessionId, since: Ts) -> bool {
    crate::records::turn_info(&host.store, id).ok().and_then(|t| t.turn_ended_at).is_some_and(|e| e > since)
}

/// Whether the turn that a text typed at `since` began is over. Where the CLI's record has told
/// turn ends, only a turn end there after `since` says so. Without one, a screen quiet for
/// `quiet_done` does, once the CLI printed something later than `since + confirm_typed`: before
/// that it has not taken the text up, however long it is silent.
pub fn turn_is_over(host: &Host, t: &Timing, id: SessionId, since: Ts, live: &SessionLive) -> bool {
    if live.busy {
        return false;
    }
    match crate::records::turn_info(&host.store, id).ok().and_then(|i| i.turn_ended_at) {
        Some(ended) => ended > since,
        None => live
            .last_output_at
            .is_some_and(|o| o > after(since, t.confirm_typed) && elapsed(o, runwick_core::now()) >= t.quiet_done),
    }
}

/// Follow a delivered request (pure on observed state, except reading the turn record).
fn track(host: &Arc<Host>, rt: &Runtime, r: &mut Request, live: Option<&SessionLive>) {
    let t = &rt.timing;
    let now = runwick_core::now();
    let Some(l) = live.filter(|l| matches!(l.phase, Phase::Running | Phase::Starting)) else {
        r.status = ReqStatus::Failed;
        r.reason = Some(match live.and_then(|l| l.error.clone()) {
            Some(e) => format!("작업자를 시작하지 못했어요: {e}"),
            None => match crate::sessions::session_record(&host.store, r.worker_id).ok().and_then(|s| s.exit_code) {
                Some(code) => format!("응답을 마치기 전에 작업자 실행이 끝났어요 (코드 {code})"),
                None => "응답을 마치기 전에 작업자 실행이 끝났어요".into(),
            },
        });
        return;
    };
    let delivered = r.delivered_at.unwrap_or(r.created_at);
    // Its text stands in the input line until the person sends it, and then the record tells the
    // end of the turn. Nothing on the screen moves it on: what came up there may be anything.
    if rt.left_unsent().contains(&r.id) {
        if !turn_ended_after(host, r.worker_id, delivered) {
            r.status = ReqStatus::NeedsInput;
            r.reason = Some(LEFT_IN_INPUT.into());
            return;
        }
        rt.left_unsent().remove(&r.id);
    }
    if let Some(a) = l.attention.as_ref().filter(|a| a.kind != AttentionKind::Notify) {
        r.status = ReqStatus::NeedsInput;
        r.reason = Some(attention_reason(a.kind));
        return;
    }
    if turn_ended_after(host, r.worker_id, delivered) && !l.busy {
        r.status = ReqStatus::Done;
        r.reason = None;
        return;
    }
    let confirm = if r.via == Via::Launch { t.confirm_launch } else { t.confirm_typed };
    let uncertain = if r.via == Via::Launch { t.uncertain_launch } else { t.uncertain_typed };
    let taken = l.last_output_at.is_some_and(|o| o > after(delivered, confirm));
    match r.status {
        ReqStatus::Delivered | ReqStatus::Uncertain if taken => {
            r.status = ReqStatus::Running;
            r.reason = None;
        }
        ReqStatus::Delivered if now > after(delivered, uncertain) => {
            r.status = ReqStatus::Uncertain;
            r.reason = Some("전달했지만 응답을 확인하지 못했어요. 자동으로 다시 보내지 않았어요".into());
        }
        ReqStatus::NeedsInput => {
            r.status = ReqStatus::Running;
            r.reason = None;
        }
        ReqStatus::Running => {
            let quiet = l.last_output_at.is_none_or(|o| elapsed(o, now) >= t.quiet_done);
            if !l.busy && quiet {
                r.status = ReqStatus::Done;
                r.reason = None;
            }
        }
        _ => {}
    }
}

/// Look at an uncertain request again on request. Never re-sends.
pub fn recheck(host: &Arc<Host>, rt: &Runtime, r: &mut Request) {
    let live = host.sessions.live(host, r.worker_id);
    track(host, rt, r, live.as_ref());
    if r.status == ReqStatus::Uncertain {
        r.reason = Some("다시 확인했지만 응답이 보이지 않아요. CLI 화면에서 직접 확인해 주세요".into());
    }
}

/// Read what the worker changed when its request ends, and note it on the timeline.
pub async fn finalize(host: &Arc<Host>, r: &mut Request) {
    let mut res = r.result.take().unwrap_or_default();
    if let Some(cwd) = worker_cwd(host, r.worker_id).filter(|c| c.is_dir()) {
        let start = db::start_tree(&host.store, r.id).unwrap_or_else(|e| {
            tracing::warn!("collab: cannot read delivery state: {}", e.message);
            None
        });
        res.files = changes::files_since(&cwd, r.start_rev.as_deref(), start).await;
        res.head_rev = changes::head(&cwd).await;
        res.fingerprint = changes::fingerprint(&cwd).await;
    }
    res.base_rev = r.start_rev.clone();
    res.collected_at = Some(runwick_core::now());
    r.result = Some(res);
    let outcome = match r.status {
        ReqStatus::Done => "응답 완료",
        ReqStatus::Cancelled => "취소",
        _ => "실패",
    };
    note_timeline(host, r, &format!("{} · {outcome}", r.title), "end");
}

pub fn note_timeline(host: &Arc<Host>, r: &Request, title: &str, phase: &str) {
    let Ok(worker) = crate::sessions::session_record(&host.store, r.worker_id) else {
        return;
    };
    let ev = NewEvent {
        project_id: worker.project_id,
        kind: EventKind::Collab,
        title: title.to_string(),
        at: runwick_core::now(),
        session_id: r.parent_id.or(Some(r.worker_id)),
        link: Some(EventLink::Collab { request: r.id, session_id: Some(r.worker_id) }),
        dedupe_key: Some(format!("collab:{}:{phase}", r.id)),
    };
    match crate::timeline::record_event(&host.store, &ev) {
        Ok(()) => host.bus.changed(&[topic::TIMELINE]),
        Err(e) => tracing::debug!("collab: timeline note skipped: {}", e.message),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use runwick_core::api::collab::Source;
    use runwick_core::api::sessions::Tool;

    #[test]
    fn delivery_text_mentions_report_only_for_delegated_work_with_guidance() {
        let now = runwick_core::now();
        let mut r = Request {
            id: uuid::Uuid::now_v7(),
            parent_id: Some(uuid::Uuid::now_v7()),
            worker_id: uuid::Uuid::now_v7(),
            previous_id: None,
            attempt: 1,
            title: "검토".into(),
            role: None,
            tool: Tool::Codex,
            prompt: "  변경을 검토해 줘 \n".into(),
            source: Source::Agent,
            via: Via::Typed,
            interrupt: false,
            status: ReqStatus::Queued,
            reason: None,
            start_rev: None,
            created_at: now,
            delivered_at: None,
            finished_at: None,
            updated_at: now,
            result: None,
            acknowledged: false,
            notes: vec![],
        };
        let t = delivery_text(&r, true);
        assert!(t.starts_with("변경을 검토해 줘\n\n(Runwick r-") && !t.contains("report"), "{t}");
        assert!(t.contains("최종 답변") && t.contains("대화 기록"), "{t}");
        assert_eq!(delivery_text(&r, false), "변경을 검토해 줘");
        let parent = r.parent_id.take();
        assert_eq!(delivery_text(&r, true), "변경을 검토해 줘");
        r.parent_id = parent;
        r.tool = Tool::Claude;
        let t = delivery_text(&r, true);
        assert!(t.starts_with("변경을 검토해 줘\n\n(Runwick r-") && t.contains("runwick report"), "{t}");
        assert_eq!(delivery_text(&r, false), "변경을 검토해 줘");
        r.parent_id = None;
        assert_eq!(delivery_text(&r, true), "변경을 검토해 줘");
        assert_eq!(attention_reason(AttentionKind::Approval), "승인 필요 · CLI 화면에서 답해 주세요");
    }
}
