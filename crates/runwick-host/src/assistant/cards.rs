//! Cards: what the assistant did to Runwick, and what it asks the person to allow.
//!
//! Every change leaves a card in the assistant's conversation ([`record`]). A risky one waits
//! until the person allows it in a Runwick window ([`confirmed`]). The assistant reads web pages
//! and files that may carry someone else's instructions, and the waiting card is what stops
//! those (unless the person allowed everything, `Prefs::ask_first`), so:
//!
//! - only a window answers or undoes a card (`super::person`);
//! - the stored status decides. An answer counts only while the card is stored as waiting, and
//!   an action runs only after the stored status went from waiting to running;
//! - a card shows the whole text it asks about, without characters that could disguise it
//!   (`text`). What is too long to show is not asked.
//!
//! Once allowed, a card always ends: done, or failed with what is known of its action.

use crate::collab;
use crate::host::Host;
use crate::projects::{get_workspace, update_project};
use crate::sessions;
use crate::store::{Store, db_err, opt_ts, ts_from_sql, ts_to_sql};
use crate::worktree;
use runwick_core::api::assistant::{Card, CardItem, CardKind, CardStatus, CardTarget, Decide};
use runwick_core::api::projects::{ProjectId, ProjectUpdate, WorkspaceId};
use runwick_core::api::sessions::{SessionId, SessionUpdate};
use runwick_core::api::worktree::Remove;
use runwick_core::rpc::{RpcError, codes, topic};
use rusqlite::types::Type;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::oneshot;
use uuid::Uuid;

mod text;
pub(super) use text::{MAX_DETAIL, one_line, shown};
use text::{MAX_LABEL, MAX_LINE, one, shorten};

/// How long a card waits for the person.
pub const CONFIRM_WAIT: Duration = Duration::from_secs(300);
/// How long after it was made a card can be undone.
pub const UNDO_WINDOW: Duration = Duration::from_secs(600);

/// Ignored files an undo names when it refuses.
const MAX_NAMED: usize = 5;
/// Clocks of the store and of the file system agree no better than this.
const SAME_MOMENT: Duration = Duration::from_secs(2);

const MAX_LISTED: u32 = 100;
const MAX_ITEMS: usize = 20;
/// Lists of places a conversation keeps.
const MAX_RESULTS: u32 = 20;
/// How long to wait before saving again how an action ended, when the store refused it.
const SAVE_AGAIN: Duration = Duration::from_secs(1);

/// The text columns come last: looking for later cards then never reads them.
pub(super) const MIGRATION: &str = "CREATE TABLE assistant_cards (
        id BLOB PRIMARY KEY,
        assistant_id BLOB NOT NULL,
        kind TEXT NOT NULL,
        status TEXT NOT NULL,
        project_id BLOB,
        workspace_id BLOB,
        session_id BLOB,
        note_id BLOB,
        created_at TEXT NOT NULL,
        decided_at TEXT,
        summary TEXT NOT NULL,
        detail TEXT,
        error TEXT,
        items TEXT NOT NULL DEFAULT '[]'
    );
    CREATE INDEX assistant_cards_conversation ON assistant_cards(assistant_id, created_at);";

/// What one host keeps in memory about its cards.
pub struct Pending {
    wait: Mutex<Duration>,
    /// Commands waiting for the answer to their card. Being told only ends the wait; the answer
    /// itself is the stored status.
    waiting: Mutex<HashMap<Uuid, oneshot::Sender<()>>>,
    /// Held while an undo runs, so that the next one sees what it did.
    undoing: tokio::sync::Mutex<()>,
}

impl Default for Pending {
    fn default() -> Self {
        Self { wait: Mutex::new(CONFIRM_WAIT), waiting: Mutex::default(), undoing: tokio::sync::Mutex::default() }
    }
}

impl Pending {
    /// Wait this long instead of [`CONFIRM_WAIT`] (tests).
    pub fn set_wait(&self, wait: Duration) {
        *self.wait.lock().unwrap_or_else(|e| e.into_inner()) = wait;
    }

    fn wait(&self) -> Duration {
        *self.wait.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn waiting(&self) -> MutexGuard<'_, HashMap<Uuid, oneshot::Sender<()>>> {
        self.waiting.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// A command's place in [`Pending::waiting`], given up when it stops waiting for any reason.
struct Waiter<'a> {
    pending: &'a Pending,
    card: Uuid,
    told: oneshot::Receiver<()>,
}

impl<'a> Waiter<'a> {
    fn new(pending: &'a Pending, card: Uuid) -> Self {
        let (tell, told) = oneshot::channel();
        pending.waiting().insert(card, tell);
        Self { pending, card, told }
    }
}

impl Drop for Waiter<'_> {
    fn drop(&mut self) {
        self.pending.waiting().remove(&self.card);
    }
}

/// What an allowed action returns.
pub struct Done<T> {
    pub value: T,
    /// Where its card leads from now on, for an action that created that place. `None` keeps the
    /// target the person was asked with.
    pub target: Option<CardTarget>,
    /// What went wrong although something was made: the card then ends failed, and still leads to
    /// `target`.
    pub error: Option<String>,
}

impl<T> From<T> for Done<T> {
    fn from(value: T) -> Self {
        Self { value, target: None, error: None }
    }
}

/// How an allowed card ends.
struct End {
    status: CardStatus,
    error: Option<String>,
    /// Replaces the card's target.
    target: Option<CardTarget>,
}

impl End {
    fn failed(error: &str) -> Self {
        Self { status: CardStatus::Failed, error: Some(error.into()), target: None }
    }
}

/// Closes the card of an action that stops without a result: it panicked, or the host drops it.
struct Unfinished<'a> {
    host: &'a Arc<Host>,
    card: Uuid,
}

impl Drop for Unfinished<'_> {
    fn drop(&mut self) {
        end_later(self.host.clone(), self.card, End::failed("하다가 멈췄어요. 일부는 되었을 수 있어요"));
    }
}

/// Leave a card for something the assistant just did. A text too long for a card is shortened
/// there, and says so.
pub fn record(
    host: &Host,
    me: SessionId,
    kind: CardKind,
    summary: String,
    detail: Option<String>,
    target: CardTarget,
) -> Result<Card, RpcError> {
    add(host, shortened(new_card(me, kind, CardStatus::Done, summary, detail, target, Vec::new())))
}

/// [`record`] for something that went wrong after it made the `target`.
pub fn record_failed(
    host: &Host,
    me: SessionId,
    kind: CardKind,
    summary: String,
    detail: Option<String>,
    target: CardTarget,
    error: &str,
) -> Result<Card, RpcError> {
    let card = shortened(new_card(me, kind, CardStatus::Failed, summary, detail, target, Vec::new()));
    add(host, Card { error: Some(error_line(error)), ..card })
}

/// Leave a card with the first places the assistant found. The window shows it with the answer it
/// belongs to, so a conversation keeps more than its newest one, but only [`MAX_RESULTS`]: lists
/// are no work, and would push the cards of work out of [`list`].
pub fn record_results(host: &Host, me: SessionId, summary: String, mut items: Vec<CardItem>) -> Result<Card, RpcError> {
    items.truncate(MAX_ITEMS);
    let card = new_card(me, CardKind::Results, CardStatus::Done, summary, None, CardTarget::default(), items);
    let card = shortened(card);
    host.store
        .tx(|tx| {
            insert(tx, &card)?;
            tx.execute(
                "DELETE FROM assistant_cards WHERE id IN (SELECT id FROM assistant_cards
                     WHERE assistant_id = ?1 AND kind = ?2 ORDER BY created_at DESC, id DESC LIMIT -1 OFFSET ?3)",
                params![me, name(CardKind::Results), MAX_RESULTS],
            )
        })
        .map_err(db_err)?;
    changed(host);
    get(&host.store, card.id)
}

/// Ask the person with a card and, once they allow it, do `run` (which is dropped unpolled
/// otherwise). `detail` is the whole text they are asked about; `INVALID` when a card cannot show
/// all of it. The card outlives the caller's connection: the answer counts even when nobody hears
/// the result any more. When everything is allowed (`Prefs::ask_first` off) nobody is asked: `run`
/// goes ahead and the card only tells of it.
pub async fn confirmed<T>(
    host: &Arc<Host>,
    me: SessionId,
    kind: CardKind,
    summary: String,
    detail: Option<String>,
    target: CardTarget,
    run: impl Future<Output = Result<Done<T>, RpcError>> + Send,
) -> Result<T, RpcError> {
    if !crate::prefs::ask_first(&host.store) {
        let card = new_card(me, kind, CardStatus::Running, summary, detail, target, Vec::new());
        let id = add(host, shortened(card))?.id;
        return carry_out(host, id, run).await;
    }
    let pending = &host.assistant.cards;
    let card = new_card(me, kind, CardStatus::Waiting, summary, detail, target, Vec::new());
    if card.summary.chars().count() > MAX_LINE || card.detail.as_ref().is_some_and(|d| d.len() > MAX_DETAIL) {
        return Err(RpcError::invalid(
            "글이 너무 길어 확인 카드에 다 보여 줄 수 없어요 / the text is too long to show for confirmation",
        ));
    }
    // Before the card can be seen, so that no answer comes too early to be told.
    let mut waiter = Waiter::new(pending, card.id);
    let id = add(host, card)?.id;
    let _ = tokio::time::timeout(pending.wait(), &mut waiter.told).await;
    // Told or not: the wait may have ended at the very moment the person answered.
    let status = end_wait(&host.store, id).inspect_err(|_| {
        // Allowed or not, it is not done now.
        end_later(host.clone(), id, End::failed("답을 확인하지 못해 하지 않았어요"));
    })?;
    drop(waiter);
    match status {
        None => return Err(RpcError::not_found("카드가 없어져 하지 않았어요 / the card is gone, so it was not done")),
        Some(CardStatus::Running) => {}
        Some(CardStatus::Denied) => return Err(declined("사용자가 거절했어요 / the person declined")),
        Some(_) => {
            changed(host);
            return Err(declined("5분 안에 답이 없어 하지 않았어요 / no answer within 5 minutes"));
        }
    }
    carry_out(host, id, run).await
}

/// Do what a running card stands for, and end the card.
async fn carry_out<T>(
    host: &Arc<Host>,
    id: Uuid,
    run: impl Future<Output = Result<Done<T>, RpcError>> + Send,
) -> Result<T, RpcError> {
    let unfinished = Unfinished { host, card: id };
    let out = run.await;
    std::mem::forget(unfinished);
    let end = match &out {
        Ok(done) => End {
            status: if done.error.is_some() { CardStatus::Failed } else { CardStatus::Done },
            error: done.error.clone(),
            target: done.target.clone(),
        },
        Err(e) => End::failed(&e.message),
    };
    // The action happened either way, so its own result is what the command gets.
    if save_end(host, id, &end).is_err() {
        end_later(host.clone(), id, end);
    }
    out.map(|done| done.value)
}

/// Save how a card ended in a task of its own, again and again while the store refuses. A card
/// that is gone needs no second try. Not where the action stopped: that may be a panic, and a
/// second one there would end the host.
fn end_later(host: Arc<Host>, id: Uuid, end: End) {
    // Without a runtime the host is stopping; `settle_at_start` closes the card then.
    let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
    runtime.spawn(async move {
        let mut told = false;
        // The wait is over too, when it is the end of the wait that could not be saved.
        while let Err(e) = end_wait(&host.store, id).and_then(|_| save_end(&host, id, &end)) {
            if !std::mem::replace(&mut told, true) {
                tracing::warn!(card = %id, "assistant: cannot save how an action ended, trying again: {}", e.message);
            }
            tokio::time::sleep(SAVE_AGAIN).await;
        }
    });
}

/// The run of conversation `me` ended: what it asked the person waits for nobody now. Each of its
/// waiting cards ends as it does when the wait runs out ([`end_wait`]), and the command behind it,
/// if there still is one, stops waiting, finds its card expired and answers as at the end of
/// [`CONFIRM_WAIT`]: nothing is done. A card already answered is left as it is.
pub(crate) fn run_ended(host: &Host, me: SessionId) -> Result<(), RpcError> {
    let waiting: Vec<Uuid> = host
        .store
        .with(|c| {
            c.prepare("SELECT id FROM assistant_cards WHERE assistant_id = ?1 AND status = ?2")?
                .query_map(params![me, name(CardStatus::Waiting)], |r| r.get(0))?
                .collect()
        })
        .map_err(db_err)?;
    if waiting.is_empty() {
        return Ok(());
    }
    let mut stored = Ok(());
    for id in waiting {
        // Stored before the command hears of it: from now on no answer moves the card on. A
        // command that is told although this failed tries to end the wait itself.
        if let Err(e) = end_wait(&host.store, id) {
            stored = Err(e);
        }
        if let Some(command) = host.assistant.cards.waiting().remove(&id) {
            let _ = command.send(());
        }
    }
    changed(host);
    stored
}

/// The person's answer (windows only). It counts once, and only while the command still waits.
pub fn decide(host: &Host, p: Decide) -> Result<Card, RpcError> {
    let pending = &host.assistant.cards;
    // A command registers before its card is stored and leaves after the card stopped waiting,
    // so a waiting card without one has nobody to act on an answer.
    let to = match (pending.waiting().contains_key(&p.card_id), p.allow) {
        (false, _) => CardStatus::Expired,
        (true, true) => CardStatus::Running,
        (true, false) => CardStatus::Denied,
    };
    let moved = advance(&host.store, p.card_id, to)?;
    if moved.is_some() {
        if let Some(command) = pending.waiting().remove(&p.card_id) {
            let _ = command.send(());
        }
        changed(host);
    }
    match moved {
        Some(card) if to != CardStatus::Expired => Ok(card),
        Some(_) => Err(too_late()),
        None => get(&host.store, p.card_id).and(Err(too_late())),
    }
}

/// Undo what a card's action created (windows only), if that is still offered now: the card may
/// have been listed long ago. A failed undo leaves the card as it was.
pub async fn undo(host: &Arc<Host>, id: Uuid) -> Result<Card, RpcError> {
    let _one_at_a_time = host.assistant.cards.undoing.lock().await;
    let card = get(&host.store, id)?;
    let Some(created) = Created::of(&card).filter(|_| card.can_undo) else {
        return Err(RpcError::new(codes::CONFLICT, "이제는 취소할 수 없는 작업이에요"));
    };
    let mut note = String::new();
    match created {
        Created::Project(id) => {
            update_project(&host.store, &ProjectUpdate { id, archived: Some(true), ..Default::default() })?;
            host.bus.changed(&[topic::PROJECTS]);
        }
        Created::Workspace(id) => remove_untouched(host, &card, id).await?,
        Created::Session(id) => {
            // First what is not delivered yet, or it would wait for an archived session forever.
            collab::cancel_queued(host, id).await?;
            sessions::stop_session(host, id, false).await?;
            let s = sessions::update_session(host, SessionUpdate { id, archived: Some(true), ..Default::default() })?;
            if card.kind == CardKind::Delegate && collab::made_its_worktree(host, id)? {
                let home = get_workspace(&host.store, s.workspace_id)?;
                let name = shorten(one_line(&home.name), MAX_LABEL, one);
                note = format!(" · 분리한 공간은 남겨 뒀어요 ({name})");
            }
        }
    }
    host.store
        .with(|c| {
            c.execute(
                "UPDATE assistant_cards SET status = ?2, summary = summary || ?3 WHERE id = ?1",
                params![id, name(CardStatus::Undone), note],
            )
        })
        .map_err(db_err)?;
    changed(host);
    get(&host.store, id)
}

/// Remove the worktree a card made, if it is still that one and nobody worked in it: the person
/// may have removed it and made another in the same folder since.
async fn remove_untouched(host: &Arc<Host>, card: &Card, id: WorkspaceId) -> Result<(), RpcError> {
    let refuse = |why: &str| RpcError::new(codes::CONFLICT, why);
    let space = get_workspace(&host.store, id).map_err(|_| refuse("작업 공간이 없어 지우지 않았어요"))?;
    if space.archived {
        return Err(refuse("이미 지운 작업 공간이라 지우지 않았어요"));
    }
    // The folder was made before the card was; a newer one is somebody else's.
    let made = std::time::SystemTime::from(card.created_at) + SAME_MOMENT;
    if std::fs::metadata(&space.path).and_then(|m| m.created()).is_ok_and(|born| born > made) {
        return Err(refuse("그 폴더는 이 카드 뒤에 새로 만든 것이라 지우지 않았어요"));
    }
    let folder = std::path::Path::new(&space.path);
    let busy = host.sessions.running_ids().into_iter().filter_map(|s| sessions::session_record(&host.store, s).ok());
    if busy.into_iter().any(|s| s.workspace_id == id || std::path::Path::new(&s.cwd).starts_with(folder)) {
        return Err(refuse("이 공간에서 실행 중인 세션이 있어 지우지 않았어요"));
    }
    let check = worktree::remove_check(host, id).await?;
    if !check.dirty.is_empty() || check.untracked > 0 || check.unpushed.is_some_and(|commits| commits > 0) {
        return Err(refuse("바뀐 파일이 있어 지우지 않았어요"));
    }
    if check.path_exists {
        // "Cannot tell" is not "nothing changed".
        match worktree::changes(folder).await {
            Ok(changes) if changes.is_empty() => {}
            Ok(_) => return Err(refuse("바뀐 파일이 있어 지우지 않았어요")),
            Err(_) => return Err(refuse("파일을 확인하지 못해 지우지 않았어요")),
        }
        let ignored =
            worktree::ignored(folder).await.map_err(|_| refuse("무시된 파일을 확인하지 못해 지우지 않았어요"))?;
        if !ignored.is_empty() {
            let names: Vec<String> = ignored.iter().take(MAX_NAMED).map(|n| one_line(n)).collect();
            let more = ignored.len().saturating_sub(MAX_NAMED);
            let more = if more > 0 { format!(" 외 {more}개") } else { String::new() };
            return Err(refuse(&format!(
                "git이 무시하는 파일({}{more})이 있어 지우지 않았어요. 지우려면 창에서 worktree를 지워 주세요",
                names.join(", ")
            )));
        }
    }
    worktree::remove(host, Remove { workspace_id: id, force: false }).await
}

/// The newest cards of a conversation, newest first.
pub fn list(store: &Store, assistant: SessionId) -> Result<Vec<Card>, RpcError> {
    store
        .with(|c| {
            let mut cards = c
                .prepare(
                    "SELECT * FROM assistant_cards WHERE assistant_id = ?1 ORDER BY created_at DESC, id DESC LIMIT ?2",
                )?
                .query_map(params![assistant, MAX_LISTED], from_row)?
                .collect::<rusqlite::Result<Vec<Card>>>()?;
            for card in &mut cards {
                card.can_undo = undoable(c, card)?;
            }
            Ok(cards)
        })
        .map_err(db_err)
}

/// Close what an earlier host left open, before anyone can answer it: the commands behind those
/// cards are gone. Returns how many cards changed.
pub fn settle_at_start(store: &Store) -> Result<usize, RpcError> {
    store
        .tx(|tx| {
            let expired = tx.execute(
                "UPDATE assistant_cards SET status = ?2 WHERE status = ?1",
                [name(CardStatus::Waiting), name(CardStatus::Expired)],
            )?;
            let failed = tx.execute(
                "UPDATE assistant_cards SET status = ?2, error = ?3 WHERE status = ?1",
                [
                    name(CardStatus::Running),
                    name(CardStatus::Failed),
                    "실행 관리자가 다시 시작되어 끝까지 했는지 알 수 없어요".into(),
                ],
            )?;
            Ok(expired + failed)
        })
        .map_err(db_err)
}

fn declined(message: &str) -> RpcError {
    RpcError::new(codes::DECLINED, message)
}

fn too_late() -> RpcError {
    RpcError::new(codes::CONFLICT, "이미 답했거나 시간이 지난 카드예요")
}

fn changed(host: &Host) {
    host.bus.changed(&[topic::ASSISTANT]);
}

fn new_card(
    assistant_id: SessionId,
    kind: CardKind,
    status: CardStatus,
    summary: String,
    detail: Option<String>,
    target: CardTarget,
    items: Vec<CardItem>,
) -> Card {
    Card {
        id: Uuid::now_v7(),
        assistant_id,
        kind,
        status,
        summary: one_line(&summary),
        detail: detail.as_deref().map(shown),
        error: None,
        target,
        created_at: runwick_core::now(),
        decided_at: None,
        can_undo: false,
        items: items.into_iter().map(|i| CardItem { label: one_line(&i.label), target: i.target }).collect(),
    }
}

/// A card that asks nothing may leave out the end of a long text.
fn shortened(mut card: Card) -> Card {
    card.summary = shorten(card.summary, MAX_LINE, one);
    card.detail = card.detail.map(|d| shorten(d, MAX_DETAIL, char::len_utf8));
    for item in &mut card.items {
        item.label = shorten(std::mem::take(&mut item.label), MAX_LABEL, one);
    }
    card
}

fn error_line(error: &str) -> String {
    shorten(one_line(error), MAX_LINE, one)
}

fn add(host: &Host, card: Card) -> Result<Card, RpcError> {
    host.store.with(|c| insert(c, &card)).map_err(db_err)?;
    changed(host);
    get(&host.store, card.id)
}

fn insert(c: &Connection, card: &Card) -> rusqlite::Result<()> {
    let items = serde_json::to_string(&card.items).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    c.execute(
        "INSERT INTO assistant_cards (id, assistant_id, kind, status, project_id, workspace_id, session_id, note_id,
            created_at, summary, detail, error, items)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        params![
            card.id,
            card.assistant_id,
            name(card.kind),
            name(card.status),
            card.target.project_id,
            card.target.workspace_id,
            card.target.session_id,
            card.target.note_id,
            ts_to_sql(&card.created_at),
            card.summary,
            card.detail,
            card.error,
            items,
        ],
    )?;
    Ok(())
}

/// Move a waiting card on, in one step. `None` when it does not wait (any more).
fn advance(store: &Store, id: Uuid, to: CardStatus) -> Result<Option<Card>, RpcError> {
    let answered = matches!(to, CardStatus::Running | CardStatus::Denied).then(|| ts_to_sql(&runwick_core::now()));
    store
        .tx(|tx| {
            let moved = tx.execute(
                "UPDATE assistant_cards SET status = ?3, decided_at = ?4 WHERE id = ?1 AND status = ?2",
                params![id, name(CardStatus::Waiting), name(to), answered],
            )?;
            if moved == 1 { find(tx, id) } else { Ok(None) }
        })
        .map_err(db_err)
}

/// The command stops waiting: a card without an answer expires. Returns what the card is then;
/// `None` when it is gone, for example because a backup was restored.
fn end_wait(store: &Store, id: Uuid) -> Result<Option<CardStatus>, RpcError> {
    store
        .tx(|tx| {
            tx.execute(
                "UPDATE assistant_cards SET status = ?3 WHERE id = ?1 AND status = ?2",
                params![id, name(CardStatus::Waiting), name(CardStatus::Expired)],
            )?;
            tx.query_row("SELECT status FROM assistant_cards WHERE id = ?1", [id], |r| named(r, 0)).optional()
        })
        .map_err(db_err)
}

/// Store how a running card ended. Nothing happens to one that does not run.
fn save_end(host: &Host, id: Uuid, end: &End) -> Result<(), RpcError> {
    let error = end.error.as_deref().map(error_line);
    let to = end.target.clone().unwrap_or_default();
    host.store
        .with(|c| {
            c.execute(
                "UPDATE assistant_cards SET status = ?3, error = ?4,
                    project_id = iif(?5, ?6, project_id), workspace_id = iif(?5, ?7, workspace_id),
                    session_id = iif(?5, ?8, session_id), note_id = iif(?5, ?9, note_id)
                 WHERE id = ?1 AND status = ?2",
                params![
                    id,
                    name(CardStatus::Running),
                    name(end.status),
                    error,
                    end.target.is_some(),
                    to.project_id,
                    to.workspace_id,
                    to.session_id,
                    to.note_id,
                ],
            )
        })
        .map_err(db_err)?;
    changed(host);
    Ok(())
}

fn get(store: &Store, id: Uuid) -> Result<Card, RpcError> {
    store.with(|c| find(c, id)).map_err(db_err)?.ok_or_else(|| RpcError::not_found("카드를 찾을 수 없어요"))
}

fn find(c: &Connection, id: Uuid) -> rusqlite::Result<Option<Card>> {
    let card = c.query_row("SELECT * FROM assistant_cards WHERE id = ?1", [id], from_row).optional()?;
    card.map(|card| Ok(Card { can_undo: undoable(c, &card)?, ..card })).transpose()
}

/// `can_undo` is left for [`undoable`] to fill in.
fn from_row(r: &Row) -> rusqlite::Result<Card> {
    let items: String = r.get("items")?;
    Ok(Card {
        id: r.get("id")?,
        assistant_id: r.get("assistant_id")?,
        kind: named(r, "kind")?,
        status: named(r, "status")?,
        summary: r.get("summary")?,
        detail: r.get("detail")?,
        error: r.get("error")?,
        target: CardTarget {
            project_id: r.get("project_id")?,
            workspace_id: r.get("workspace_id")?,
            session_id: r.get("session_id")?,
            note_id: r.get("note_id")?,
        },
        created_at: ts_from_sql(&r.get::<_, String>("created_at")?),
        decided_at: opt_ts(r.get("decided_at")?),
        can_undo: false,
        items: serde_json::from_str(&items).unwrap_or_default(),
    })
}

/// What an action that can be undone created.
enum Created {
    Project(ProjectId),
    Workspace(WorkspaceId),
    Session(SessionId),
}

impl Created {
    fn of(card: &Card) -> Option<Self> {
        let t = &card.target;
        match card.kind {
            CardKind::ProjectAdd => t.project_id.map(Self::Project),
            CardKind::WorktreeNew => t.workspace_id.map(Self::Workspace),
            CardKind::SessionStart | CardKind::Delegate => t.session_id.map(Self::Session),
            _ => None,
        }
    }
}

/// Done a moment ago, and no later card of any conversation is about what it created. A list of
/// results only shows places, so it is not one.
fn undoable(c: &Connection, card: &Card) -> rusqlite::Result<bool> {
    let age = (runwick_core::now() - card.created_at).to_std().unwrap_or_default();
    if card.status != CardStatus::Done || age > UNDO_WINDOW {
        return Ok(false);
    }
    let (column, id) = match Created::of(card) {
        Some(Created::Project(id)) => ("project_id", id),
        Some(Created::Workspace(id)) => ("workspace_id", id),
        Some(Created::Session(id)) => ("session_id", id),
        None => return Ok(false),
    };
    if let Some(Created::Workspace(space)) = Created::of(card) {
        // A removed worktree is not the card's to undo, and its folder may be somebody else's now.
        let removed: bool = c
            .query_row("SELECT archived FROM workspaces WHERE id = ?1", [space], |r| r.get(0))
            .optional()?
            .unwrap_or(false);
        if removed {
            return Ok(false);
        }
    }
    c.query_row(
        &format!(
            "SELECT NOT EXISTS (SELECT 1 FROM assistant_cards
             WHERE {column} = ?1 AND kind <> ?2 AND (created_at, id) > (?3, ?4))"
        ),
        params![id, name(CardKind::Results), ts_to_sql(&card.created_at), card.id],
        |r| r.get(0),
    )
}

/// Kinds and statuses are stored under their names in the API.
fn name(value: impl Serialize) -> String {
    match serde_json::to_value(value) {
        Ok(Value::String(name)) => name,
        other => unreachable!("a kind or status has a name: {other:?}"),
    }
}

fn named<T: DeserializeOwned>(r: &Row, column: impl rusqlite::RowIndex) -> rusqlite::Result<T> {
    serde_json::from_value(Value::String(r.get(column)?))
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(0, Type::Text, Box::new(e)))
}

#[cfg(test)]
mod tests;
