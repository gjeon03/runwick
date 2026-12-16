//! Keep the index untrusted until its postings agree with this database's messages.
//! File stores use a separate WAL connection for maintenance so readers can scan throughout.

use crate::host::Host;
use crate::store::Store;
use runwick_core::rpc::topic;
use rusqlite::{Connection, ErrorCode, OpenFlags, Transaction, TransactionBehavior};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const CHECKING: &str = "검색 색인을 확인하는 중이에요. 원문에서 찾은 결과를 보여줘요.";
pub(crate) const VERIFIED: &str = "UPDATE record_index_check SET verified = 1";
const UNVERIFIED: &str = "UPDATE record_index_check SET verified = 0";

#[derive(Default)]
pub(crate) struct State {
    notice: Option<String>,
    running: bool,
}

impl State {
    pub(crate) fn load(c: &Connection) -> rusqlite::Result<Mutex<Self>> {
        let verified = c.query_row("SELECT verified FROM record_index_check", [], |r| r.get::<_, bool>(0))?;
        Ok(Mutex::new(Self { notice: (!verified).then(|| CHECKING.into()), running: false }))
    }

    fn claim(&mut self) -> bool {
        if self.notice.is_none() || self.running {
            return false;
        }
        self.running = true;
        true
    }
}

/// Execute a query that can use the index or scan the same filtered source rows.
pub(super) fn query<T>(
    store: &Store,
    c: &Connection,
    uses_index: bool,
    run: impl Fn(bool) -> rusqlite::Result<T>,
) -> rusqlite::Result<(T, Option<String>)> {
    let notice = store.record_index.lock().unwrap().notice.clone();
    if notice.is_some() || !uses_index {
        return Ok((run(false)?, notice));
    }
    match run(true) {
        Ok(result) => Ok((result, None)),
        Err(error) => {
            tracing::warn!(%error, "search index failed; scanning messages");
            // If the disk itself cannot be written, still serve the source and retry in memory.
            let _ = c.execute(UNVERIFIED, []);
            store.record_index.lock().unwrap().notice = Some(CHECKING.into());
            Ok((run(false)?, Some(CHECKING.into())))
        }
    }
}

pub(super) fn schedule(host: &Arc<Host>) {
    if !host.store.record_index.lock().unwrap().claim() {
        return;
    }
    let host = host.clone();
    tokio::spawn(async move {
        let mut delay = Duration::from_secs(5);
        loop {
            let h = host.clone();
            let result = tokio::task::spawn_blocking(move || maintain(&h.store))
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| {
                    r.map_err(|e| {
                        tracing::warn!(error = %e, "search index maintenance failed");
                        crate::store::db_err(e).message
                    })
                });
            if finish(&host, result) {
                return;
            }
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(Duration::from_secs(300));
        }
    });
}

fn finish(host: &Host, result: Result<(), String>) -> bool {
    let mut state = host.store.record_index.lock().unwrap();
    let ready = result.is_ok();
    match result {
        Ok(()) => {
            state.notice = None;
            state.running = false;
        }
        Err(error) => {
            tracing::warn!(%error, "search index maintenance failed; will retry");
            state.notice =
                Some(format!("검색 색인 복구를 다시 시도할 예정이에요 ({error}). 원문에서 찾은 결과를 보여줘요."));
        }
    }
    drop(state);
    host.bus.changed(&[topic::MESSAGES]);
    ready
}

fn maintain(store: &Store) -> rusqlite::Result<()> {
    let path = store.with(|c| Ok(c.path().filter(|p| !p.is_empty()).map(str::to_owned)))?;
    if let Some(path) = path {
        let c = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        c.busy_timeout(Duration::from_secs(2))?;
        c.execute_batch("PRAGMA foreign_keys = ON; PRAGMA secure_delete = ON;")?;
        check_or_rebuild(&c)
    } else {
        store.with(check_or_rebuild)
    }
}

fn check_or_rebuild(c: &Connection) -> rusqlite::Result<()> {
    let tx = Transaction::new_unchecked(c, TransactionBehavior::Immediate)?;
    let exists = tx.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name = 'messages_fts')", [], |r| {
        r.get::<_, bool>(0)
    })?;
    if exists {
        match tx.execute_batch("INSERT INTO messages_fts(messages_fts, rank) VALUES('integrity-check', 1)") {
            Ok(()) => {
                tx.execute_batch("DROP TABLE IF EXISTS messages_fts_new")?;
                tx.execute(VERIFIED, [])?;
                return tx.commit();
            }
            Err(e) if e.sqlite_error_code() == Some(ErrorCode::DatabaseCorrupt) => (),
            Err(e) => return Err(e),
        }
    }
    // End the failed check before starting fresh transactions for the shadow table.
    drop(tx);
    rebuild(c)
}

pub(super) fn rebuild(c: &Connection) -> rusqlite::Result<()> {
    prepare(c)?;
    let mut last = 0;
    while let Some(end) = copy_batch(c, last)? {
        last = end;
    }
    swap(c, last)
}

pub(super) fn prepare(c: &Connection) -> rusqlite::Result<()> {
    let tx = c.unchecked_transaction()?;
    tx.execute(UNVERIFIED, [])?;
    tx.execute_batch(
        "DROP TABLE IF EXISTS messages_fts_new;
         CREATE VIRTUAL TABLE messages_fts_new USING fts5(text, content='messages', content_rowid='rid',
             tokenize='trigram case_sensitive 0');",
    )?;
    tx.commit()
}

pub(super) fn copy_batch(c: &Connection, last: i64) -> rusqlite::Result<Option<i64>> {
    let tx = Transaction::new_unchecked(c, TransactionBehavior::Immediate)?;
    let end = tx.query_row(
        "SELECT MAX(rid) FROM (SELECT rid FROM messages WHERE rid > ?1 ORDER BY rid LIMIT 2000)",
        [last],
        |r| r.get::<_, Option<i64>>(0),
    )?;
    if let Some(end) = end {
        tx.execute(
            "INSERT INTO messages_fts_new(rowid, text) SELECT rid, text FROM messages WHERE rid > ?1 AND rid <= ?2",
            [last, end],
        )?;
    }
    tx.commit()?;
    Ok(end)
}

pub(super) fn swap(c: &Connection, last: i64) -> rusqlite::Result<()> {
    let tx = c.unchecked_transaction()?;
    tx.execute("INSERT INTO messages_fts_new(rowid, text) SELECT rid, text FROM messages WHERE rid > ?1", [last])?;
    // An update, deletion, or restore behind the cursor invalidates the copy. Roll back
    // without touching the old table and try again after the writer has finished.
    tx.execute_batch("INSERT INTO messages_fts_new(messages_fts_new, rank) VALUES('integrity-check', 1)")?;
    tx.execute_batch(&format!(
        "DROP TRIGGER IF EXISTS messages_ai;
         DROP TRIGGER IF EXISTS messages_ad;
         DROP TRIGGER IF EXISTS messages_au;
         DROP TABLE IF EXISTS messages_fts;
         ALTER TABLE messages_fts_new RENAME TO messages_fts;
         {}",
        super::FTS_TRIGGERS
    ))?;
    tx.execute(VERIFIED, [])?;
    tx.commit()
}
