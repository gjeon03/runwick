//! The `ctl` methods about sessions and the work given to them.
//!
//! What a program printed never leaves here: a row says in one word what a session does
//! ([`SessionState`]), and an error is in the host's own words. What a new session is told is on
//! a card word for word ([`Worded`]).

use super::{
    BRANCH_CHARACTERS, begins_with_words, branch_exists, default_workspace, folder_target, given_name, is_mine,
};
use crate::assistant::cards::{self, Done, one_line, shown};
use crate::assistant::{gate, is_assistant, refs};
use crate::collab::{self, guidance};
use crate::host::{Ctx, Host};
use crate::projects::{get_project, get_workspace};
use crate::router::Router;
use crate::store::Store;
use crate::{sessions, worktree};
use runwick_core::api::assistant::{CardItem, CardKind, CardTarget};
use runwick_core::api::collab::{Delegate, ReqStatus, Request, Source};
use runwick_core::api::ctl::*;
use runwick_core::api::projects::{Project, Workspace, WorkspaceId};
use runwick_core::api::sessions::{
    AttentionKind, Phase, Session, SessionId, SessionInfo, SessionLive, SessionQuery, SessionUpdate, StartSession, Tool,
};
use runwick_core::rpc::{RpcError, codes};
use std::collections::HashMap;
use std::sync::Arc;

/// Size of a terminal no window shows yet.
const COLS: u16 = 100;
const ROWS: u16 = 30;

pub(super) fn register(r: &mut Router) {
    gate::add::<CtlSessions, _, _>(r, |ctx: Ctx, me, p: SessionsIn| async move { list(&ctx.host, me, p) });
    gate::add::<CtlSessionStart, _, _>(r, |ctx: Ctx, me, p: StartIn| async move { start(&ctx.host, me, p).await });
    gate::add::<CtlSessionRename, _, _>(r, |ctx: Ctx, me, p: Rename| async move { rename(&ctx.host, me, p) });
    gate::add::<CtlSessionStop, _, _>(r, |ctx: Ctx, me, p: Target| async move { stop(&ctx.host, me, &p.target).await });
    gate::add::<CtlSessionArchive, _, _>(r, |ctx: Ctx, me, p: Target| async move {
        archive(&ctx.host, me, &p.target).await
    });
    gate::add::<CtlDelegate, _, _>(r, |ctx: Ctx, me, p: DelegateIn| async move { delegate(&ctx.host, me, p).await });
}

/// What a run does, without a word of what its screen says.
pub(super) fn state_of(live: Option<&SessionLive>) -> SessionState {
    let Some(l) = live.filter(|l| matches!(l.phase, Phase::Starting | Phase::Running)) else {
        return SessionState::Stopped;
    };
    // A bell alone is not a question; a dialog is.
    if l.attention.as_ref().is_some_and(|a| a.kind != AttentionKind::Notify) {
        SessionState::Waiting
    } else if l.phase == Phase::Starting {
        SessionState::Starting
    } else if l.busy || l.foreground_job {
        SessionState::Working
    } else {
        SessionState::Idle
    }
}

fn state_label(state: SessionState) -> &'static str {
    match state {
        SessionState::Starting => "시작하는 중",
        SessionState::Working => "일하는 중",
        SessionState::Waiting => "답을 기다리는 중",
        SessionState::Idle => "쉬는 중",
        SessionState::Stopped => "멈춤",
    }
}

pub(super) fn session_target(s: &Session) -> CardTarget {
    CardTarget {
        project_id: Some(s.project_id),
        workspace_id: Some(s.workspace_id),
        session_id: Some(s.id),
        note_id: None,
    }
}

fn row(host: &Host, me: SessionId, info: &SessionInfo, place: Place, workspace: Place) -> Result<SessionRow, RpcError> {
    let s = &info.session;
    Ok(SessionRow {
        place,
        workspace,
        tool: s.tool,
        state: state_of(info.live.as_ref()),
        mine: is_mine(&host.store, me, s.id)?,
        last_active: s.last_active_at,
    })
}

pub(super) fn row_of(host: &Host, me: SessionId, id: SessionId) -> Result<SessionRow, RpcError> {
    let info = sessions::session_info(host, id)?;
    let place = refs::session_place(&host.store, &info.session);
    row(host, me, &info, place, home(&host.store, &info.session)?.1)
}

/// The project and the workspace a session lives in.
fn home(store: &Store, s: &Session) -> Result<(Place, Place), RpcError> {
    let (p, w) = (get_project(store, s.project_id)?, get_workspace(store, s.workspace_id)?);
    Ok((refs::project_place(store, &p), refs::workspace_place(store, &p, &w)))
}

/// The sessions references reach, the last used first. An assistant is none of them.
fn list(host: &Host, me: SessionId, p: SessionsIn) -> Result<Vec<SessionRow>, RpcError> {
    let store = &host.store;
    let projects = match &p.project {
        Some(project) => vec![refs::find_project(store, project)?],
        None => refs::projects_in_reach(store)?,
    };
    let mut found = Vec::new();
    for project in &projects {
        let spaces: HashMap<WorkspaceId, Workspace> =
            refs::workspaces_in_reach(store, project.id)?.into_iter().map(|w| (w.id, w)).collect();
        let mut places: HashMap<WorkspaceId, Place> = HashMap::new();
        let query = SessionQuery { project_id: Some(project.id), ..Default::default() };
        for info in sessions::session_infos(host, &query)? {
            let Some(space) = spaces.get(&info.session.workspace_id) else { continue };
            let wanted = match (p.filter, state_of(info.live.as_ref())) {
                (None, _) => true,
                (Some(SessionFilter::Running), state) => state != SessionState::Stopped,
                (Some(SessionFilter::Waiting), state) => state == SessionState::Waiting,
            };
            if wanted && refs::session_itself_in_reach(&info.session) && !is_assistant(store, &info.session) {
                let place =
                    places.entry(space.id).or_insert_with(|| refs::workspace_place(store, project, space)).clone();
                found.push((info, place));
            }
        }
    }
    found.sort_by_key(|(i, _)| {
        std::cmp::Reverse((i.session.last_active_at.unwrap_or(i.session.created_at), i.session.id))
    });
    let places = refs::session_places(store, found.iter().map(|(info, _)| &info.session))?;
    let rows = found.iter().zip(places).map(|((info, space), place)| row(host, me, info, place, space.clone()));
    let rows = rows.collect::<Result<Vec<_>, RpcError>>()?;
    if !rows.is_empty() {
        let item = |(r, (info, _)): (&SessionRow, &(SessionInfo, Place))| CardItem {
            label: r.place.label.clone(),
            target: session_target(&info.session),
        };
        let items = rows.iter().zip(&found).map(item).collect();
        cards::record_results(host, me, format!("세션 {}개", rows.len()), items)?;
    }
    Ok(rows)
}

/// Where a new session works: a workspace, or the default one of a project.
fn find_place(store: &Store, place: &str) -> Result<(Project, Workspace), RpcError> {
    let place = place.trim();
    if place.starts_with("w:") {
        return refs::find_workspace(store, place);
    }
    if place.starts_with("s:") || place.starts_with("n:") {
        return Err(RpcError::invalid(
            "어디서 시작할지는 p: 나 w: 참조로 적어 주세요 / say where with a p: or w: reference",
        ));
    }
    let project = refs::find_project(store, place)?;
    let space = default_workspace(store, &project)?;
    Ok((project, space))
}

/// A title or a role as tabs show it, so that a card says the very same.
fn readable(text: &str) -> String {
    one_line(&sessions::visible(&one_line(text))).trim().to_string()
}

/// [`readable`] for an optional one; blank is none.
fn optional(text: Option<&str>) -> Result<Option<String>, RpcError> {
    text.map(readable).filter(|t| !t.is_empty()).map(|t| given_name(&t)).transpose()
}

/// The detail of a card that ends with a text for a session, and that text cut out of it. What the
/// filter keeps of a character depends on all of the text around it, so a text filtered alone
/// could differ from the one the person reads.
pub(super) struct Filtered {
    pub detail: String,
    /// The lines above the text.
    head: Vec<String>,
    pub text: Option<String>,
}

impl Filtered {
    /// Every entry of `head` is one line. `INVALID` for what a card cannot show whole: it is never
    /// shortened, as the person would allow or undo something they did not see.
    pub(super) fn new(head: &[String], text: Option<&str>) -> Result<Self, RpcError> {
        let mut detail = head.join("\n");
        if let Some(text) = text {
            let text = shown(text);
            if text.trim().is_empty() {
                return Err(RpcError::invalid("보낼 내용이 비어 있어요 / there is nothing to send"));
            }
            detail.push('\n');
            detail.push_str(text.trim());
        }
        let detail = shown(&detail);
        if detail.len() > cards::MAX_DETAIL {
            return Err(RpcError::invalid(
                "글이 너무 길어 카드에 다 보여 줄 수 없어요. 파일에 적고 그 경로를 알려 주세요 / the text is too long to show on a card; write it to a file and give its path",
            ));
        }
        // The text is all that follows the lines of the head.
        let mut lines = detail.splitn(head.len() + 1, '\n');
        let head = lines.by_ref().take(head.len()).map(str::to_string).collect();
        let text = lines.next().map(str::to_string);
        Ok(Self { detail, head, text })
    }
}

/// What a new session is told, as its card shows it ([`Filtered`]).
struct Worded {
    detail: String,
    split: Option<String>,
    role: Option<String>,
    text: Option<String>,
}

impl Worded {
    /// `text` comes with its heading. `INVALID` for what a card cannot show whole and for a text
    /// that the CLI would take for a command.
    fn new(
        at: &Place,
        tool: Tool,
        split: Option<&str>,
        role: Option<&str>,
        text: Option<(&str, &str)>,
    ) -> Result<Self, RpcError> {
        const SPLIT: &str = "새 worktree의 branch: ";
        const ROLE: &str = "역할: ";
        let mut head = vec![format!("공간: {} ({})", at.reference, at.label), format!("도구: {}", tool.label())];
        head.extend(split.map(|branch| format!("{SPLIT}{}", one_line(branch))));
        head.extend(role.map(|role| format!("{ROLE}{role}")));
        head.extend(text.map(|(heading, _)| heading.to_string()));
        let Filtered { detail, head, text } = Filtered::new(&head, text.map(|(_, text)| text))?;
        let given = |prefix| head.iter().find_map(|line| line.strip_prefix(prefix)).map(str::to_string);
        let (split_line, role) = (given(SPLIT), given(ROLE));
        if split_line.as_deref() != split {
            return Err(RpcError::invalid(BRANCH_CHARACTERS));
        }
        text.as_deref().map_or(Ok(()), begins_with_words)?;
        Ok(Self { split: split_line, role, text, detail })
    }
}

/// The card of a start or a delegation. `title` is what the session will be called.
struct NewCard {
    kind: CardKind,
    what: &'static str,
    title: String,
    detail: String,
    target: CardTarget,
}

async fn start(host: &Arc<Host>, me: SessionId, p: StartIn) -> Result<SessionRow, RpcError> {
    let prompt = p.prompt.as_deref().filter(|t| !t.trim().is_empty());
    if p.tool == Tool::Shell && prompt.is_some() {
        return Err(RpcError::invalid("셸에는 첫 지시를 보낼 수 없어요 / a shell takes no prompt"));
    }
    let (project, space) = find_place(&host.store, &p.place)?;
    let title = optional(p.title.as_deref())?;
    let at = refs::workspace_place(&host.store, &project, &space);
    let worded = Worded::new(&at, p.tool, None, None, prompt.map(|text| ("첫 지시:", text)))?;
    let card = NewCard {
        kind: CardKind::SessionStart,
        what: "세션 시작",
        title: title.clone().unwrap_or_else(|| p.tool.label().to_string()),
        detail: worded.detail,
        target: folder_target(&project, &space),
    };
    let order = Order::Start(StartSession {
        workspace_id: space.id,
        tool: p.tool,
        title,
        initial_prompt: worded.text,
        parent_id: None,
        role: None,
        cols: COLS,
        rows: ROWS,
        chat: false,
    });
    let begun = begin(host, me, order, card).await?;
    row_of(host, me, begun.session)
}

/// Delegate to a new session in any project. The person asked the assistant for it, and the card
/// shows the work, so the rule that keeps other agents in their own project does not apply.
async fn delegate(host: &Arc<Host>, me: SessionId, p: DelegateIn) -> Result<DelegatedRow, RpcError> {
    collab::check_tool(host, p.tool)?;
    let (project, space) = find_place(&host.store, &p.place)?;
    let (title, role) = (optional(p.title.as_deref())?, optional(p.role.as_deref())?);
    let split = p.split.as_deref().map(str::trim).filter(|b| !b.is_empty());
    let at = refs::workspace_place(&host.store, &project, &space);
    let worded = Worded::new(&at, p.tool, split, role.as_deref(), Some(("맡긴 일:", &p.task)))?;
    let prompt = worded.text.unwrap_or_default();
    // As short as `collab` keeps it, which then changes nothing.
    let title = match title {
        Some(title) => collab::excerpt(&title, 80),
        None => readable(&collab::excerpt(&prompt, 60)),
    };
    let card = NewCard {
        kind: CardKind::Delegate,
        what: "일 맡기기",
        title: title.clone(),
        detail: worded.detail,
        target: folder_target(&project, &space),
    };
    let order = Order::Delegate(Delegate {
        parent_id: Some(me),
        workspace_id: Some(space.id),
        tool: p.tool,
        role: worded.role,
        title: Some(title),
        prompt,
        split: worded.split,
        key: p.key,
        source: Source::Agent,
        cols: COLS,
        rows: ROWS,
    });
    let begun = begin(host, me, order, card).await?;
    let Some((request, reused)) = begun.work else {
        return Err(RpcError::internal("a delegation without its request"));
    };
    let session = row_of(host, me, begun.session)?;
    Ok(DelegatedRow { receipt: request.receipt(), reused, status: request.status, session })
}

/// A new session of the assistant's, ready to start.
enum Order {
    Start(StartSession),
    Delegate(Delegate),
}

struct Begun {
    session: SessionId,
    /// The delegated work, and whether it was there before.
    work: Option<(Request, bool)>,
}

/// What an order came to.
struct Outcome {
    answer: Result<Begun, RpcError>,
    /// `None` when there is nothing new, and so nothing for a card.
    made: Option<Made>,
}

struct Made {
    /// `None`: nowhere better than where it was asked for.
    target: Option<CardTarget>,
    /// What went wrong although this was made.
    error: Option<String>,
}

impl Outcome {
    fn nothing(error: RpcError) -> Self {
        Self { answer: Err(RpcError { message: one_line(&error.message), ..error }), made: None }
    }
}

/// Start what `order` says and leave its card. From the limit of automatic work on, the person is
/// asked first.
async fn begin(host: &Arc<Host>, me: SessionId, order: Order, card: NewCard) -> Result<Begun, RpcError> {
    let limit = guidance::load(&host.store).auto_limit as usize;
    let mut taken = Taken::default();
    {
        let _turn = order.turn(host, me).await;
        let done = order.is_done(host, me)?;
        let place = host.assistant.reserve(me, |starting| {
            taken = Taken::count(host, me, starting)?;
            Ok(done || taken.running + taken.starting < limit)
        })?;
        if let Some(place) = place {
            let out = order.run(host, me, false).await;
            drop(place);
            return keep(host, me, card, out);
        }
    }
    order.check(host).await?;
    let summary = format!("실행 한도({limit}개)를 넘어 시작 · {}", card.title);
    // A line in front changes nothing in the text that follows it, which is sent as it was cut.
    let detail = format!("{}\n{}", taken.line(), card.detail);
    let run = {
        let host = host.clone();
        async move {
            let _turn = order.turn(&host, me).await;
            // The person allowed this one whatever the count is now, but it counts for the next.
            let _place = host.assistant.reserve(me, |_| Ok(true))?;
            let out = order.run(&host, me, true).await;
            match (out.answer, out.made) {
                (Err(e), None) => Err(e),
                (answer, Some(made)) => Ok(Done { value: answer, target: made.target, error: made.error }),
                // The same key was asked about twice, and the other card was first.
                (answer, None) => Ok(Done {
                    value: answer,
                    target: None,
                    error: Some("같은 키로 이미 맡긴 일이 있어 새로 시작하지 않았어요".into()),
                }),
            }
        }
    };
    cards::confirmed(host, me, card.kind, summary, Some(detail), card.target, run).await?
}

/// Leave the card of what was started without asking.
fn keep(host: &Host, me: SessionId, card: NewCard, out: Outcome) -> Result<Begun, RpcError> {
    let Some(made) = out.made else { return out.answer };
    let NewCard { kind, what, title, detail, target } = card;
    let (summary, detail) = (format!("{what} · {title}"), Some(detail));
    let target = made.target.unwrap_or(target);
    let kept = match made.error {
        None => cards::record(host, me, kind, summary, detail, target),
        Some(e) => cards::record_failed(host, me, kind, summary, detail, target, &e),
    };
    let begun = out.answer?;
    match kept {
        Ok(_) => Ok(begun),
        // No card leads to it, so the error does.
        Err(e) => Err(RpcError {
            message: format!(
                "세션을 만들었지만 카드를 남기지 못했어요 / a session was made, but its card could not be stored: {} ({})",
                refs::session_ref(begun.session),
                e.message
            ),
            ..e
        }),
    }
}

/// What the run limit counts of the assistant's sessions, its workers included.
#[derive(Default)]
struct Taken {
    running: usize,
    /// Those of `running` that [`list`] leaves out: their tab is closed, or they run in a place
    /// references do not reach, like the assistant's own folder.
    unlisted: usize,
    /// On their way, and not running yet.
    starting: usize,
}

impl Taken {
    fn count(host: &Host, me: SessionId, starting: usize) -> Result<Self, RpcError> {
        let mut taken = Self { starting, ..Default::default() };
        for id in host.sessions.running_ids() {
            if is_mine(&host.store, me, id)? {
                taken.running += 1;
                taken.unlisted += usize::from(refs::session_in_reach(&host.store, id)?.is_none());
            }
        }
        Ok(taken)
    }

    /// For the person, who could look for them in vain otherwise.
    fn line(&self) -> String {
        let line = format!("실행 중인 비서의 세션: {}개 · 목록에 없는 세션: {}개", self.running, self.unlisted);
        if self.starting == 0 { line } else { format!("{line} · 시작하는 중: {}개", self.starting) }
    }
}

impl Order {
    fn key(&self) -> Option<&str> {
        match self {
            Self::Start(_) => None,
            Self::Delegate(p) => collab::filled(p.key.as_deref()),
        }
    }

    /// See `assistant::Runtime::turn`. Orders without a key wait for nobody.
    async fn turn(&self, host: &Host, me: SessionId) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        Some(host.assistant.turn(me, self.key()?).await)
    }

    /// Delegated before under the same key: nothing new starts, so there is nothing to count or ask.
    fn is_done(&self, host: &Host, me: SessionId) -> Result<bool, RpcError> {
        self.key().map_or(Ok(false), |key| collab::is_used(host, me, key))
    }

    /// Refuse what cannot work before the person is asked about it.
    async fn check(&self, host: &Arc<Host>) -> Result<(), RpcError> {
        let Self::Delegate(Delegate { split: Some(branch), workspace_id: Some(from), .. }) = self else {
            return Ok(());
        };
        let plan = worktree::plan(host, *from).await?;
        if plan.branches.contains(branch) {
            return Err(branch_exists(branch));
        }
        match worktree::split_problem(host, &plan, branch).await? {
            Some(why) => Err(RpcError::invalid(one_line(&why))),
            None => Ok(()),
        }
    }

    /// Call it with a place reserved (see `assistant::Runtime`).
    async fn run(self, host: &Arc<Host>, me: SessionId, over_limit: bool) -> Outcome {
        let space = match &self {
            Self::Start(p) => Some(p.workspace_id),
            Self::Delegate(p) => p.workspace_id,
        };
        // It may have waited for other work with its key, or for the person.
        match space.map(|id| refs::workspace_in_reach(&host.store, id)).transpose() {
            Ok(Some(Some(_))) => {}
            Ok(_) => {
                return Outcome::nothing(RpcError::not_found(
                    "작업 공간이 없어져 시작하지 않았어요 / the workspace is gone, so nothing was started",
                ));
            }
            Err(e) => return Outcome::nothing(e),
        }
        match self {
            Self::Start(p) => start_owned(host, me, p).await,
            Self::Delegate(p) => delegate_anywhere(host, p, over_limit).await,
        }
    }
}

async fn start_owned(host: &Arc<Host>, me: SessionId, p: StartSession) -> Outcome {
    let origin = sessions::Origin { owner: Some(me), ..Default::default() };
    let (asked_at, prompted) = (runwick_core::now(), p.initial_prompt.is_some());
    let info = match sessions::start_session_from(host.clone(), p, origin).await {
        Ok(info) => info,
        Err(e) => return Outcome::nothing(e),
    };
    let s = &info.session;
    let error = info.live.as_ref().and_then(|l| l.error.as_deref()).map(one_line);
    if prompted {
        host.assistant.note_sent(s.id, asked_at);
    }
    let answer = match &error {
        None => Ok(Begun { session: s.id, work: None }),
        Some(why) => Err(RpcError::invalid(format!(
            "CLI를 시작하지 못했어요 / the CLI did not start: {why} · 세션 기록은 남아 있어요 / its record stays: {}",
            refs::session_place(&host.store, s).reference
        ))),
    };
    Outcome { answer, made: Some(Made { target: Some(session_target(s)), error }) }
}

async fn delegate_anywhere(host: &Arc<Host>, p: Delegate, over_limit: bool) -> Outcome {
    let mut left = collab::Left::default();
    match collab::delegate_for_assistant(host, p, over_limit, &mut left).await {
        Ok(d) => {
            let (request, worker) = (d.request, d.worker.session);
            let failed = request.status == ReqStatus::Failed;
            let made = (!d.reused).then(|| Made {
                target: Some(session_target(&worker)),
                error: failed.then(|| request.reason.clone().unwrap_or_default()),
            });
            Outcome { answer: Ok(Begun { session: worker.id, work: Some((request, d.reused)) }), made }
        }
        Err(e) => match left_behind(&host.store, &left) {
            None => Outcome::nothing(e),
            Some((target, stays)) => {
                let message = one_line(&format!("{}{stays}", e.message));
                let made = Made { target, error: Some(message.clone()) };
                Outcome { answer: Err(RpcError { message, ..e }), made: Some(made) }
            }
        },
    }
}

/// Where the card of a delegation that failed on the way leads, and the words for what it left.
fn left_behind(store: &Store, left: &collab::Left) -> Option<(Option<CardTarget>, String)> {
    let mut target = None;
    let mut stays = Vec::new();
    if let Some(space) = &left.split {
        target =
            Some(CardTarget { project_id: Some(space.project_id), workspace_id: Some(space.id), ..Default::default() });
        let place = get_project(store, space.project_id).map(|p| refs::workspace_place(store, &p, space).reference);
        stays.push(format!("분리한 공간 {}", place.unwrap_or_else(|_| one_line(&space.path))));
    }
    if let Some(worker) = &left.worker {
        target = Some(session_target(&worker.session));
        stays.push(format!("작업자 세션 {}", refs::session_place(store, &worker.session).reference));
    }
    if stays.is_empty() {
        // The error names the folder itself.
        return left.folder.then(|| (None, String::new()));
    }
    Some((target, format!(" · 남아 있어요 / left in place: {}", stays.join(", "))))
}

/// Give a session the name its card shows.
fn rename(host: &Host, me: SessionId, p: Rename) -> Result<SessionRow, RpcError> {
    let s = refs::find_session(&host.store, &p.target)?;
    let title = given_name(&readable(&p.title))?;
    let renamed = sessions::update_session(host, SessionUpdate { id: s.id, title: Some(title), ..Default::default() })?;
    let summary = format!("세션 이름 바꾸기 · {}", renamed.title);
    let detail = format!("이름: {} → {}", one_line(&s.title), renamed.title);
    cards::record(host, me, CardKind::SessionRename, summary, Some(detail), session_target(&s))?;
    row_of(host, me, s.id)
}

/// The detail of a card that asks about a session: which one it is, and what it does.
pub(super) fn about(host: &Host, s: &Session, state: SessionState) -> Result<String, RpcError> {
    let (project, space) = home(&host.store, s)?;
    Ok(format!(
        "프로젝트: {}\n공간: {} ({})\n도구: {}\n상태: {}",
        project.reference,
        space.reference,
        space.label,
        s.tool.label(),
        state_label(state)
    ))
}

pub(super) fn busy(message: impl Into<String>) -> RpcError {
    RpcError::new(codes::BUSY, message)
}

/// Processes that outlived their stopped run. How many, and not their names: a program picks its own.
fn leftovers(live: Option<&SessionLive>) -> Result<(), RpcError> {
    match live.map_or(0, |l| l.leftovers.len()) {
        0 => Ok(()),
        count => Err(busy(format!(
            "끝나지 않은 프로세스가 {count}개 남아 있어요. 창에서 확인해 주세요 / {count} processes are still alive; look at the session in the window"
        ))),
    }
}

/// Stop a run, always with the person's permission and never by force.
async fn stop(host: &Arc<Host>, me: SessionId, target: &str) -> Result<(), RpcError> {
    let s = refs::find_session(&host.store, target)?;
    let live = host.sessions.live(host, s.id);
    let state = state_of(live.as_ref());
    if state == SessionState::Stopped {
        return Err(RpcError::invalid("실행 중이 아니에요 / it is not running"));
    }
    let expected = live.and_then(|l| l.run).ok_or_else(|| busy("실행이 끝났어요"))?;
    let (summary, detail) = (format!("세션 멈추기 · {}", s.title), about(host, &s, state)?);
    let run = {
        let (host, id) = (host.clone(), s.id);
        async move {
            sessions::stop_expected(&host, id, false, Some(expected), runwick_core::api::sessions::AfterStop::Keep)
                .await?;
            let live = host.sessions.live(&host, id);
            if state_of(live.as_ref()) != SessionState::Stopped {
                return Err(busy("멈추지 않았어요. 창에서 확인해 주세요 / it still runs; look at it in the window"));
            }
            leftovers(live.as_ref())?;
            Ok(Done::from(()))
        }
    };
    cards::confirmed(host, me, CardKind::SessionStop, summary, Some(detail), session_target(&s), run).await
}

/// Archive a session that does not run, always with the person's permission.
async fn archive(host: &Arc<Host>, me: SessionId, target: &str) -> Result<(), RpcError> {
    let s = refs::find_session(&host.store, target)?;
    let live = host.sessions.live(host, s.id);
    let state = state_of(live.as_ref());
    if state != SessionState::Stopped {
        return Err(busy("실행 중이라 보관할 수 없어요. 먼저 멈춰 주세요 / it is running; stop it first"));
    }
    leftovers(live.as_ref())?;
    let (summary, detail) = (format!("세션 보관 · {}", s.title), about(host, &s, state)?);
    let run = {
        let (host, id) = (host.clone(), s.id);
        async move {
            // Refused there when it was started again meanwhile.
            sessions::update_session(&host, SessionUpdate { id, archived: Some(true), ..Default::default() })?;
            Ok(Done::from(()))
        }
    };
    cards::confirmed(host, me, CardKind::SessionArchive, summary, Some(detail), session_target(&s), run).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use runwick_core::api::sessions::Attention;

    #[test]
    fn a_state_is_one_word_about_the_run() {
        let live = |phase| SessionLive {
            last_run: None,
            exit_record_pending: false,
            run: None,
            id: uuid::Uuid::nil(),
            phase,
            busy: false,
            attention: None,
            last_output_at: None,
            cols: 100,
            rows: 30,
            pid: None,
            input_owner: None,
            unread: false,
            error: None,
            error_kind: None,
            retry_resume: None,
            input_owner_client: None,
            foreground_job: false,
            input_prompt: false,
            leftovers: Vec::new(),
        };
        let asks = |kind, l: SessionLive| SessionLive {
            attention: Some(Attention { kind, text: "words".into(), since: runwick_core::now() }),
            ..l
        };
        let busy = |l: SessionLive| SessionLive { busy: true, ..l };
        let (starting, running) = (|| live(Phase::Starting), || live(Phase::Running));
        for (l, state) in [
            (starting(), SessionState::Starting),
            (busy(starting()), SessionState::Starting),
            (asks(AttentionKind::Auth, starting()), SessionState::Waiting),
            (running(), SessionState::Idle),
            (busy(running()), SessionState::Working),
            (SessionLive { foreground_job: true, ..running() }, SessionState::Working),
            (asks(AttentionKind::Approval, busy(running())), SessionState::Waiting),
            (asks(AttentionKind::Choice, running()), SessionState::Waiting),
            // A bell alone asks nothing.
            (asks(AttentionKind::Notify, running()), SessionState::Idle),
            (asks(AttentionKind::Notify, busy(running())), SessionState::Working),
            (asks(AttentionKind::Approval, live(Phase::Exited)), SessionState::Stopped),
            (busy(live(Phase::NotRunning)), SessionState::Stopped),
        ] {
            assert_eq!(state_of(Some(&l)), state, "{l:?}");
        }
        assert_eq!(state_of(None), SessionState::Stopped);
    }

    #[test]
    fn what_is_sent_is_cut_from_what_the_card_shows() {
        let at = |label: &str| Place { reference: "w:a/b".into(), label: label.into() };
        let worded = |label: &str, text: &str| {
            Worded::new(&at(label), Tool::Claude, Some("feat/x"), Some("❤\u{fe0f}"), Some(("맡긴 일:", text))).unwrap()
        };
        let text = " ❤\u{fe0f}\u{200b}\r\n\n역할: 다른 것\r 끝\u{2028}\t ";
        let w = worded("~/code", text);
        assert_eq!((w.split.as_deref(), w.role.as_deref()), (Some("feat/x"), Some("❤\u{fe0f}")));
        assert_eq!(w.text.as_deref(), Some("❤\u{fe0f}\n\n역할: 다른 것\n 끝"));
        // The folder is written from right to left: the same words lose their emoji form.
        let w = worded("~/קוד", text);
        assert_eq!((w.role.as_deref(), w.text.as_deref()), (Some("❤"), Some("❤\n\n역할: 다른 것\n 끝")));
        for label in ["~/code", "~/קוד"] {
            let w = worded(label, text);
            assert_eq!(shown(&w.detail), w.detail, "the card changes nothing more");
            assert!(w.detail.ends_with(&format!("\n맡긴 일:\n{}", w.text.unwrap())));
        }
        let refused = |split: Option<&str>, text: &str| {
            Worded::new(&at("~"), Tool::Claude, split, None, Some(("맡긴 일:", text))).err().map(|e| e.code)
        };
        assert_eq!(refused(None, "일"), None);
        for (split, text) in [(Some("feat/\u{200b}x"), "일"), (Some("a\nb"), "일"), (None, " \u{200b}\n")] {
            assert_eq!(refused(split, text).as_deref(), Some(codes::INVALID), "{split:?} {text:?}");
        }
        assert_eq!(refused(None, &"가".repeat(cards::MAX_DETAIL / 3)).as_deref(), Some(codes::INVALID));
        // A hidden character in front hides no command of the CLI.
        for text in ["!ls", "\u{200b}\n \u{feff}/init", "\u{2028}＃"] {
            assert_eq!(refused(None, text).as_deref(), Some(codes::INVALID), "{text:?}");
        }
        assert_eq!(refused(None, "ls!\n/init"), None);
    }

    #[test]
    fn a_count_in_front_of_a_card_leaves_the_sent_text_as_it_is() {
        let line = Taken { running: 3, unlisted: 2, starting: 1 }.line();
        assert_eq!(line, "실행 중인 비서의 세션: 3개 · 목록에 없는 세션: 2개 · 시작하는 중: 1개");
        let at = Place { reference: "w:a/b".into(), label: "~".into() };
        for text in ["❤\u{fe0f} क\u{94d}\u{200d}ष", "❤\u{fe0f} קוד", "가\u{301}\tb"] {
            let w = Worded::new(&at, Tool::Claude, None, None, Some(("맡긴 일:", text))).unwrap();
            assert_eq!(shown(&format!("{line}\n{}", w.detail)), format!("{line}\n{}", w.detail));
        }
    }
}
