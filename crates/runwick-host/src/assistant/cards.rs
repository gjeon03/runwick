//! Cards: what the assistant did to Runwick, and what it asks the person to allow.
//!
//! Every change leaves a card in the assistant's conversation ([`record`]). A risky one waits
//! until the person allows it in a Runwick window ([`confirmed`]). The assistant reads web pages
//! and files that may carry someone else's instructions, and the waiting card is what stops
//! those, so:
//!
//! - only a window answers or undoes a card (`super::person`);
//! - the stored status decides. An answer counts only while the card is stored as waiting, and
//!   an action runs only after the stored status went from waiting to running;
//! - a card shows the whole text it asks about, without characters that could disguise it
//!   (`text`). What is too long to show is not asked.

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
pub(super) use text::shown;
use text::{MAX_DETAIL, MAX_LABEL, MAX_LINE, one, one_line, shorten};

/// How long a card waits for the person.
pub const CONFIRM_WAIT: Duration = Duration::from_secs(300);
/// How long after it was made a card can be undone.
pub const UNDO_WINDOW: Duration = Duration::from_secs(600);

const MAX_LISTED: u32 = 100;
const MAX_ITEMS: usize = 20;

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

/// Leave a card with the first places the assistant found.
pub fn record_results(host: &Host, me: SessionId, summary: String, mut items: Vec<CardItem>) -> Result<Card, RpcError> {
    items.truncate(MAX_ITEMS);
    let card = new_card(me, CardKind::Results, CardStatus::Done, summary, None, CardTarget::default(), items);
    add(host, shortened(card))
}

/// Ask the person with a card and, once they allow it, do `run` (which is dropped unpolled
/// otherwise). `detail` is the whole text they are asked about; `INVALID` when a card cannot show
/// all of it. The card outlives the caller's connection: the answer counts even when nobody hears
/// the result any more.
pub async fn confirmed<T>(
    host: &Arc<Host>,
    me: SessionId,
    kind: CardKind,
    summary: String,
    detail: Option<String>,
    target: CardTarget,
    run: impl Future<Output = Result<T, RpcError>> + Send,
) -> Result<T, RpcError> {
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
    let status = end_wait(&host.store, id)?;
    drop(waiter);
    match status {
        CardStatus::Running => {}
        CardStatus::Denied => return Err(declined("사용자가 거절했어요 / the person declined")),
        _ => {
            changed(host);
            return Err(declined("5분 안에 답이 없어 하지 않았어요 / no answer within 5 minutes"));
        }
    }
    let out = run.await;
    let (to, error) = match &out {
        Ok(_) => (CardStatus::Done, None),
        Err(e) => (CardStatus::Failed, Some(e.message.as_str())),
    };
    // The action happened either way, so its own result is what the command gets.
    if let Err(e) = advance(&host.store, id, CardStatus::Running, to, error) {
        tracing::warn!(card = %id, "assistant: cannot save how an action ended: {}", e.message);
    }
    changed(host);
    out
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
    let moved = advance(&host.store, p.card_id, CardStatus::Waiting, to, None)?;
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
        Created::Workspace(id) => remove_untouched(host, id).await?,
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

/// Remove a worktree nobody worked in yet.
async fn remove_untouched(host: &Arc<Host>, id: WorkspaceId) -> Result<(), RpcError> {
    let check = worktree::remove_check(host, id).await?;
    if !check.dirty.is_empty() || check.untracked > 0 || check.unpushed.is_some_and(|commits| commits > 0) {
        return Err(RpcError::new(codes::CONFLICT, "바뀐 파일이 있어 지우지 않았어요"));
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

fn add(host: &Host, card: Card) -> Result<Card, RpcError> {
    let items = serde_json::to_string(&card.items).map_err(RpcError::internal)?;
    host.store
        .with(|c| {
            c.execute(
                "INSERT INTO assistant_cards (id, assistant_id, kind, status, project_id, workspace_id, session_id,
                    note_id, created_at, summary, detail, items)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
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
                    items,
                ],
            )
        })
        .map_err(db_err)?;
    changed(host);
    get(&host.store, card.id)
}

/// Move a card on from status `from`, in one step. `None` when it is not (or no longer) there.
fn advance(
    store: &Store,
    id: Uuid,
    from: CardStatus,
    to: CardStatus,
    error: Option<&str>,
) -> Result<Option<Card>, RpcError> {
    let error = error.map(|e| shorten(one_line(e), MAX_LINE, one));
    let answered = matches!(to, CardStatus::Running | CardStatus::Denied).then(|| ts_to_sql(&runwick_core::now()));
    store
        .tx(|tx| {
            let moved = tx.execute(
                "UPDATE assistant_cards SET status = ?3, error = ?4, decided_at = COALESCE(?5, decided_at)
                 WHERE id = ?1 AND status = ?2",
                params![id, name(from), name(to), error, answered],
            )?;
            if moved == 1 { find(tx, id) } else { Ok(None) }
        })
        .map_err(db_err)
}

/// The command stops waiting: a card without an answer expires. Returns what the card is then.
fn end_wait(store: &Store, id: Uuid) -> Result<CardStatus, RpcError> {
    store
        .tx(|tx| {
            tx.execute(
                "UPDATE assistant_cards SET status = ?3 WHERE id = ?1 AND status = ?2",
                params![id, name(CardStatus::Waiting), name(CardStatus::Expired)],
            )?;
            tx.query_row("SELECT status FROM assistant_cards WHERE id = ?1", [id], |r| named(r, 0))
        })
        .map_err(db_err)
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
