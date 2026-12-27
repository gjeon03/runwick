//! Keyset pagination over a host's message rows. A new collection keeps its original
//! upper row id while the user pages backward, including when newer messages arrive.
use super::{Among, Store, build, match_expr, scope_counts, snippet, terms};
use crate::records::{db, repair};
use crate::store::ts_from_sql;
use runwick_core::api::records::{PageQuery, SearchCursor, SearchPage, SearchRow};
use rusqlite::{Connection, Transaction, params_from_iter, types::Value};
use uuid::Uuid;

pub(in crate::records) fn read(store: &Store, q: &PageQuery) -> rusqlite::Result<SearchPage> {
    store.snapshot(|tx| read_snapshot(store, tx, q))
}

pub(in crate::records) fn read_snapshot(
    store: &Store,
    tx: &Transaction,
    q: &PageQuery,
) -> rusqlite::Result<SearchPage> {
    // A WAL restore on another connection can run concurrently. Read the generation,
    // watermark, and hits from one snapshot for both indexed and fallback queries.
    let generation: Uuid = tx.query_row("SELECT generation FROM record_search_state WHERE id=1", [], |r| r.get(0))?;
    if q.after.as_ref().is_some_and(|cursor| cursor.generation != generation) {
        return Ok(SearchPage { stale: true, ..Default::default() });
    }
    let words = terms(&q.search.text);
    let (collecting, incomplete) = scope_counts(tx, &q.search.scope, Among::All)?;
    let mut page = SearchPage { collecting, incomplete, ..Default::default() };
    if words.is_empty() && !q.search.pinned_only {
        return Ok(page);
    }
    let indexed = match_expr(&words).is_some();
    let ((hits, next), error) = repair::query(store, tx, indexed, |index| rows(tx, q, &words, index, generation))?;
    page.scanned = !words.is_empty() && (!indexed || error.is_some());
    page.index_error = error;
    page.hits = hits;
    page.next = next;
    Ok(page)
}

fn rows(
    c: &Connection,
    q: &PageQuery,
    words: &[String],
    index: bool,
    generation: Uuid,
) -> rusqlite::Result<(Vec<SearchRow>, Option<SearchCursor>)> {
    let mut filter = build(&q.search, words, index, Among::All);
    let max_rid = match &q.after {
        Some(after) => after.max_rid,
        None => c.query_row("SELECT COALESCE(MAX(rid),0) FROM messages", [], |r| r.get(0))?,
    };
    let join = if filter.where_sql.is_empty() { " WHERE " } else { " AND " };
    filter.where_sql.push_str(join);
    filter.where_sql.push_str("m.rid <= ?");
    filter.params.push(Value::Integer(max_rid));
    if let Some(after) = &q.after {
        filter.where_sql.push_str(" AND (m.at, m.rid) < (?,?)");
        filter.params.extend([Value::Text(after.last_at.clone()), Value::Integer(after.last_rid)]);
    }
    let limit = if q.search.limit == 0 { super::DEFAULT_LIMIT } else { q.search.limit.min(super::MAX_LIMIT) };
    let sql = format!(
        "SELECT m.rid, m.at, m.id, m.project_id, m.session_id, m.role, m.sidechain, m.text,
        s.title, COALESCE(p.name,''), s.tool, s.origin_host IS NULL,
        EXISTS(SELECT 1 FROM pins WHERE message_id=m.id)
        FROM messages m JOIN sessions s ON s.id=m.session_id LEFT JOIN projects p ON p.id=m.project_id
        {} ORDER BY m.at DESC,m.rid DESC LIMIT {}",
        filter.where_sql,
        limit + 1
    );
    let mut stmt = c.prepare(&sql)?;
    let mut rows = stmt.query(params_from_iter(filter.params))?;
    let mut hits = Vec::new();
    let mut next = None;
    while let Some(row) = rows.next()? {
        if hits.len() == limit as usize {
            return Ok((hits, next));
        }
        let at: String = row.get(1)?;
        let (snippet, highlights) = snippet(row.get_ref(7)?.as_str()?, words);
        hits.push(SearchRow {
            id: row.get(2)?,
            project_id: row.get(3)?,
            session_id: row.get(4)?,
            role: db::role_from_sql(&row.get::<_, String>(5)?),
            sidechain: row.get(6)?,
            at: ts_from_sql(&at),
            session_title: crate::sessions::visible(&row.get::<_, String>(8)?),
            project_name: row.get(9)?,
            tool: db::tool_from_sql(&row.get::<_, String>(10)?),
            original: row.get(11)?,
            pinned: row.get(12)?,
            snippet,
            highlights,
        });
        next = Some(SearchCursor { generation, max_rid, last_at: at, last_rid: row.get(0)? });
    }
    Ok((hits, None))
}
