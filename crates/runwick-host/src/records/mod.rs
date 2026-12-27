//! Conversation records (no AI): collection from the CLIs' transcripts, keyword search, pins
//! and context reading.
//!
//! - `parse`: transcript lines → messages; `locate`: where transcripts live
//! - `capture`: cursor per session, background following of live runs
//! - `db`: message/cursor tables and reads; `search`: the index; `pins`: pins
//!
//! For other features (call from a blocking context or keep it short — the store is shared):
//! - [`turn_info`]: newest answer and turn end of a session (collaboration)
//! - [`session_messages`]: the newest messages of one session (handoff)

mod capture;
mod conversation;
mod db;
pub(crate) mod locate;
pub(crate) mod parse;
mod pins;
pub(crate) mod repair;
mod search;

use crate::host::{Ctx, Host};
use crate::router::Router;
use crate::store::{Migration, Store, db_err};
pub(crate) use capture::Collector;
use runwick_core::api::projects::{ById, ProjectId};
use runwick_core::api::records::*;
use runwick_core::api::sessions::SessionId;
use runwick_core::rpc::{RpcError, topic};
use std::sync::Arc;

/// Index triggers (also recreated after a rebuild, see `repair::swap`).
macro_rules! fts_triggers {
    () => {
        "CREATE TRIGGER messages_ai AFTER INSERT ON messages BEGIN
             INSERT INTO messages_fts (rowid, text) VALUES (new.rid, new.text);
         END;
         CREATE TRIGGER messages_ad AFTER DELETE ON messages BEGIN
             INSERT INTO messages_fts (messages_fts, rowid, text) VALUES ('delete', old.rid, old.text);
         END;
         CREATE TRIGGER messages_au AFTER UPDATE OF text ON messages BEGIN
             INSERT INTO messages_fts (messages_fts, rowid, text) VALUES ('delete', old.rid, old.text);
             INSERT INTO messages_fts (rowid, text) VALUES (new.rid, new.text);
         END;"
    };
}

pub(crate) const FTS_TRIGGERS: &str = fts_triggers!();

pub const MIGRATIONS: &[Migration] = &[
    (
        "records_1",
        concat!(
            "CREATE TABLE messages (
            rid INTEGER PRIMARY KEY,
            id BLOB NOT NULL UNIQUE,
            session_id BLOB NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
            project_id BLOB NOT NULL,
            workspace_id BLOB NOT NULL,
            -- Identity inside the transcript; the same line read twice is stored once.
            provider_msg_id TEXT NOT NULL,
            seq INTEGER NOT NULL,
            role TEXT NOT NULL,
            text TEXT NOT NULL,
            at TEXT NOT NULL,
            collected_at TEXT NOT NULL,
            sidechain INTEGER NOT NULL DEFAULT 0,
            tool_name TEXT,
            UNIQUE (session_id, provider_msg_id)
        );
        CREATE INDEX messages_session_seq ON messages(session_id, seq);
        CREATE INDEX messages_project_at ON messages(project_id, at);
        CREATE INDEX messages_at ON messages(at);
        CREATE VIRTUAL TABLE messages_fts USING fts5(text, content='messages', content_rowid='rid',
            tokenize='trigram case_sensitive 0');
        ",
            fts_triggers!(),
            "
        CREATE TABLE record_sources (
            session_id BLOB PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
            conv_id TEXT,
            path TEXT,
            offset INTEGER NOT NULL DEFAULT 0,
            head_len INTEGER NOT NULL DEFAULT 0,
            head_hash TEXT,
            next_seq INTEGER NOT NULL DEFAULT 0,
            state TEXT NOT NULL,
            last_error TEXT,
            last_collected_at TEXT,
            last_checked_at TEXT,
            turn_ended_at TEXT
        );
        -- No foreign keys: a pin keeps its snapshot when the message or session is gone.
        CREATE TABLE pins (
            id BLOB PRIMARY KEY,
            kind TEXT NOT NULL,
            title TEXT NOT NULL,
            note TEXT NOT NULL DEFAULT '',
            text TEXT NOT NULL,
            message_id BLOB,
            session_id BLOB,
            project_id BLOB,
            session_title TEXT NOT NULL DEFAULT '',
            tool TEXT,
            source_at TEXT NOT NULL,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );
        CREATE INDEX pins_message ON pins(message_id);
        CREATE INDEX pins_project ON pins(project_id, created_at);
        CREATE INDEX pins_created ON pins(created_at);"
        ),
    ),
    (
        "records_index_check_1",
        "CREATE TABLE record_index_check (id INTEGER PRIMARY KEY CHECK (id = 1), verified INTEGER NOT NULL);
     INSERT INTO record_index_check (id, verified) SELECT 1, NOT EXISTS(SELECT 1 FROM messages);",
    ),
    (
        "records_search_generation_1",
        "CREATE TABLE record_search_state (id INTEGER PRIMARY KEY CHECK (id = 1), generation BLOB NOT NULL);
         INSERT INTO record_search_state VALUES (1, randomblob(16));
         CREATE TRIGGER messages_search_generation BEFORE DELETE ON messages
         WHEN old.rid = (SELECT MAX(rid) FROM messages) BEGIN
             UPDATE record_search_state SET generation = randomblob(16);
         END;",
    ),
    (
        "records_conversation_order",
        "CREATE INDEX messages_conversation_order ON messages(session_id, seq, id)
         WHERE sidechain=0 AND role IN ('user','assistant');",
    ),
];

async fn collector(host: &Host) -> Arc<Collector> {
    if let Some(c) = host.records.get() {
        return c.clone();
    }
    // Reading the login environment may wait for the login shell once.
    let roots = tokio::task::spawn_blocking(locate::Roots::from_login_env).await.unwrap_or_else(|_| locate::Roots {
        claude: runwick_core::paths::user_home().join(".claude").join("projects"),
        codex: runwick_core::paths::user_home().join(".codex").join("sessions"),
    });
    host.records.get_or_init(|| Arc::new(Collector::new(roots))).clone()
}

/// Even a short-lived run can finish between background polls.
pub(crate) fn run_ended(host: &Host, id: SessionId) {
    // The wait thread may finish before the collector's first poll.
    host.records.get_or_init(|| Arc::new(Collector::new(locate::Roots::from_login_env()))).ended(id);
}

pub(crate) async fn finish_pending(host: &Arc<Host>) -> Result<(), RpcError> {
    if let Some(collector) = host.records.get() {
        for id in collector.pending_ends() {
            finish_conversation(host, id).await?;
        }
    }
    Ok(())
}

pub(crate) async fn finish_conversation(host: &Arc<Host>, id: SessionId) -> Result<(), RpcError> {
    let collector = collector(host).await;
    let host = host.clone();
    tokio::task::spawn_blocking(move || {
        let mut out = capture::Outcome::default();
        let result = collector.finish_conversation(&host.store, id, &mut out);
        capture::announce(&host, out);
        result.map_err(|e| RpcError::internal(format!("이전 대화 기록을 저장하지 못했어요. 다시 시도해 주세요. {e:#}")))
    })
    .await
    .map_err(RpcError::internal)?
}

/// Start background collection (called once after the host starts).
pub fn boot(host: &Arc<Host>) {
    repair::schedule(host);
    let host = host.clone();
    tokio::spawn(async move {
        let c = collector(&host).await;
        capture::run(host, c).await;
    });
}

async fn blocking<T: Send + 'static>(
    host: &Arc<Host>,
    f: impl FnOnce(&Store) -> Result<T, RpcError> + Send + 'static,
) -> Result<T, RpcError> {
    let h = host.clone();
    tokio::task::spawn_blocking(move || f(&h.store)).await.map_err(RpcError::internal)?
}

pub fn register(r: &mut Router) {
    r.add::<RecordsStatus, _, _>(|ctx: Ctx, q: StatusQuery| async move {
        let running = ctx.host.sessions.running_ids();
        let f = db::StatusFilter { project_id: q.project_id, session_id: q.session_id };
        blocking(&ctx.host, move |s| s.with(|c| db::statuses(c, &f, &running)).map_err(db_err)).await
    });
    r.add::<RecordsSearchPage, _, _>(|ctx: Ctx, q: PageQuery| async move {
        let page = blocking(&ctx.host, move |s| search::page::read(s, &q).map_err(db_err)).await?;
        if page.index_error.is_some() {
            repair::schedule(&ctx.host);
        }
        Ok(page)
    });
    r.add::<RecordsSearch, _, _>(
        |ctx: Ctx, q: SearchQuery| async move { searched(&ctx.host, q, search::Among::All).await },
    );
    r.add::<RecordsConversationPage, _, _>(|ctx: Ctx, q: ConversationQuery| async move {
        blocking(&ctx.host, move |store| conversation::page(store, &q)).await
    });
    r.add::<RecordsMessageTextPage, _, _>(|ctx: Ctx, q: MessageTextQuery| async move {
        blocking(&ctx.host, move |store| conversation::text(store, &q)).await
    });
    r.add::<RecordsContext, _, _>(|ctx: Ctx, q: ContextQuery| async move {
        blocking(&ctx.host, move |s| {
            s.with(|c| db::context(c, &q))
                .map_err(db_err)?
                .ok_or_else(|| RpcError::not_found("기록에서 찾을 수 없어요"))
        })
        .await
    });
    r.add::<RecordsTurn, _, _>(
        |ctx: Ctx, p: ById| async move { blocking(&ctx.host, move |s| turn_info(s, p.id)).await },
    );
    r.add::<RecordsCollect, _, _>(|ctx: Ctx, p: ById| async move {
        let host = ctx.host.clone();
        let c = collector(&host).await;
        let out = capture::pass(&host, &c, vec![p.id], true).await;
        tracing::debug!(session = %p.id, added = out.added, "collected on request");
        let f = db::StatusFilter { project_id: None, session_id: Some(p.id) };
        let live = host.sessions.running_ids();
        blocking(&host, move |s| s.with(|c| db::statuses(c, &f, &live)).map_err(db_err))
            .await?
            .into_iter()
            .next()
            .ok_or_else(|| RpcError::not_found("세션을 찾을 수 없어요"))
    });
    r.add::<PinsList, _, _>(|ctx: Ctx, q: PinQuery| async move {
        blocking(&ctx.host, move |s| s.with(|c| pins::list(c, &q, None)).map_err(db_err)).await
    });
    r.add::<PinsGet, _, _>(|ctx: Ctx, p: ById| async move {
        blocking(&ctx.host, move |s| s.with(|c| pins::get(c, p.id)).map_err(db_err)).await
    });
    r.add::<PinsCreate, _, _>(|ctx: Ctx, p: NewPin| async move {
        let (pin, created) = blocking(&ctx.host, move |s| pins::create(s, &p)).await?;
        if created {
            ctx.host.bus.changed(&[topic::PINS, topic::TIMELINE]);
        }
        Ok(pin)
    });
    r.add::<PinsUpdate, _, _>(|ctx: Ctx, u: PinUpdate| async move {
        let pin = blocking(&ctx.host, move |s| pins::update(s, &u)).await?;
        ctx.host.bus.changed(&[topic::PINS, topic::TIMELINE]);
        Ok(pin)
    });
    r.add::<PinsRemove, _, _>(|ctx: Ctx, p: ById| async move {
        if blocking(&ctx.host, move |s| pins::remove(s, p.id)).await? {
            ctx.host.bus.changed(&[topic::PINS, topic::TIMELINE]);
        }
        Ok(())
    });
}

/// Search, and rebuild the index when it failed.
async fn searched(host: &Arc<Host>, q: SearchQuery, among: search::Among) -> Result<SearchResult, RpcError> {
    let out = blocking(host, move |s| search::search(s, &q, among).map_err(db_err)).await?;
    if out.index_error.is_some() {
        repair::schedule(host);
    }
    Ok(out)
}

/// [`RecordsSearch`] of every project for `text`, the newest `limit` hits, among what the person
/// and the agents wrote (`search::Among::Conversations`).
pub async fn search_conversations(host: &Arc<Host>, text: &str, limit: u32) -> Result<SearchResult, RpcError> {
    let q = SearchQuery { text: text.to_string(), limit, ..Default::default() };
    searched(host, q, search::Among::Conversations).await
}

/// What the person and the agent wrote in a session, without tool rows and what a CLI's own
/// subagent wrote: the newest `limit` lines, oldest first, and whether there are older ones.
pub fn conversation_tail(store: &Store, session: SessionId, limit: usize) -> Result<(Vec<Message>, bool), RpcError> {
    let mut lines = store
        .with(|c| {
            db::messages_where(
                c,
                "WHERE m.session_id = ?1 AND m.role IN ('user', 'assistant') AND m.sidechain = 0
                 ORDER BY m.seq DESC, m.id DESC LIMIT ?2",
                rusqlite::params![session, limit as i64 + 1],
            )
        })
        .map_err(db_err)?;
    let more = lines.len() > limit;
    lines.truncate(limit);
    lines.reverse();
    Ok((lines, more))
}

/// The newest `limit` messages of a session (all roles; tool rows are "도구 사용: …"), oldest
/// first. Blocking.
pub fn session_messages(store: &Store, session_id: SessionId, limit: usize) -> Result<Vec<Message>, RpcError> {
    store.with(|c| db::session_tail(c, session_id, limit)).map_err(db_err)
}

/// Read stored handoff material together without collecting or modifying the source.
pub fn handoff_records(store: &Store, session: SessionId) -> Result<(Vec<Message>, Vec<Pin>), RpcError> {
    store
        .with(|c| {
            let messages = db::messages_where(
                c,
                "WHERE m.session_id = ?1 AND m.role IN ('user', 'assistant') ORDER BY m.seq, m.id",
                [session],
            )?;
            let pins = pins::list(c, &PinQuery { session_id: Some(session), project_id: None }, None)?;
            Ok((messages, pins))
        })
        .map_err(db_err)
}

/// The newest assistant answer of a session and when its newest turn ended. Blocking.
pub fn turn_info(store: &Store, session_id: SessionId) -> Result<TurnInfo, RpcError> {
    store.with(|c| db::turn_info(c, session_id)).map_err(db_err)
}

/// Whether the CLI saved the session's conversation, so `--resume` can continue it: its
/// messages are in the records, or (before they are collected) Claude's transcript exists.
/// Every Claude session gets its id at launch, so an id alone does not mean anything was
/// saved. A Codex thread id is only known once its file exists. Blocking.
pub fn conversation_saved(store: &Store, s: &runwick_core::api::sessions::Session) -> bool {
    use runwick_core::api::sessions::Tool;
    let Some(id) = s.provider_conv_id.as_deref() else { return false };
    if session_messages(store, s.id, 1).is_ok_and(|m| !m.is_empty()) {
        return true;
    }
    match s.tool {
        Tool::Claude => locate::claude_transcript(&locate::Roots::from_login_env().claude, &s.cwd, id, true).is_some(),
        Tool::Codex => true,
        Tool::Shell => false,
    }
}

/// Pins of a project, newest first (for timeline and handover).
pub fn project_pins(store: &Store, project_id: ProjectId, limit: u32) -> Result<Vec<Pin>, RpcError> {
    let q = PinQuery { project_id: Some(project_id), session_id: None };
    store.with(|c| pins::list(c, &q, Some(limit))).map_err(db_err)
}

#[cfg(test)]
mod tests;
