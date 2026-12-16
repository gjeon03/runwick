//! Read the person's main dialogue in transcript order. SQLite returns bounded byte
//! slices so a single pasted file cannot fill a wire frame or a Rust message list.
use super::{Store, db, db_err};
use runwick_core::api::records::*;
use runwick_core::rpc::RpcError;
use rusqlite::{Connection, MAIN_DB, OptionalExtension, params};

pub(super) const ROWS: usize = 24;
pub(super) const PREVIEW_BYTES: usize = 2048;
pub(super) const TEXT_BYTES: usize = 16 * 1024;

pub(super) fn select(older: bool) -> String {
    let before = if older { "AND (seq,id) < (?3,?4)" } else { "" };
    format!(
        "SELECT id, seq, role, rid
         FROM messages WHERE session_id=?1 AND sidechain=0 AND role IN ('user','assistant')
         {before} ORDER BY seq DESC, id DESC LIMIT ?2"
    )
}

pub(super) fn page(store: &Store, q: &ConversationQuery) -> Result<ConversationPage, RpcError> {
    store
        .with(|c| {
            let tx = c.unchecked_transaction()?;
            let exists: bool =
                tx.query_row("SELECT EXISTS(SELECT 1 FROM sessions WHERE id=?1)", [q.session_id], |r| r.get(0))?;
            if !exists {
                return Ok(None);
            }
            let mut st = tx.prepare_cached(&select(q.before.is_some()))?;
            let limit = (ROWS + 1) as i64;
            let mut rows = match q.before {
                Some(cursor) => st.query(params![q.session_id, limit, cursor.seq, cursor.id])?,
                None => st.query(params![q.session_id, limit])?,
            };
            let mut page = ConversationPage::default();
            while let Some(row) = rows.next()? {
                if page.messages.len() == ROWS {
                    page.has_older = true;
                    break;
                }
                let (_, bytes) = read_section(&tx, row.get(3)?, 0, PREVIEW_BYTES)?;
                let (text, truncated) = utf8_prefix(&bytes, PREVIEW_BYTES).map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(3, rusqlite::types::Type::Blob, Box::new(error))
                })?;
                page.messages.push(ConversationMessage {
                    id: row.get(0)?,
                    seq: row.get(1)?,
                    role: db::role_from_sql(&row.get::<_, String>(2)?),
                    text,
                    truncated,
                });
            }
            page.messages.reverse();
            Ok(Some(page))
        })
        .map_err(db_err)?
        .ok_or_else(|| RpcError::not_found("세션을 찾을 수 없어요."))
}

pub(super) fn text(store: &Store, q: &MessageTextQuery) -> Result<MessageTextPage, RpcError> {
    let invalid_offset = || RpcError::invalid("메시지 본문의 읽기 위치가 올바르지 않아요.");
    let offset = usize::try_from(q.offset).map_err(|_| invalid_offset())?;
    let (length, bytes) = store
        .with(|c| {
            let tx = c.unchecked_transaction()?;
            let rid: Option<i64> = tx.query_row(
            "SELECT rid FROM messages WHERE id=?1 AND session_id=?2 AND sidechain=0 AND role IN ('user','assistant')",
            params![q.id, q.session_id], |r| r.get(0)
        ).optional()?;
            rid.map(|rid| read_section(&tx, rid, offset, TEXT_BYTES)).transpose()
        })
        .map_err(db_err)?
        .ok_or_else(|| RpcError::not_found("대화에서 메시지를 찾을 수 없어요."))?;
    if offset > length {
        return Err(invalid_offset());
    }
    let (text, more) = utf8_prefix(&bytes, TEXT_BYTES).map_err(|_| invalid_offset())?;
    let next_offset = more.then_some(q.offset + text.len() as u64);
    Ok(MessageTextPage { text, next_offset })
}

/// SQLite's substr(CAST(text AS BLOB), ...) materializes the entire input. Incremental
/// reads use the same TEXT column and touch only the requested bytes of its payload.
fn read_section(c: &Connection, rid: i64, offset: usize, cap: usize) -> rusqlite::Result<(usize, Vec<u8>)> {
    let blob = c.blob_open(MAIN_DB, c"messages", c"text", rid, true)?;
    let len = blob.len();
    let mut bytes = vec![0; len.saturating_sub(offset).min(cap + 1)];
    if !bytes.is_empty() {
        blob.read_at_exact(&mut bytes, offset)?;
    }
    Ok((len, bytes))
}

/// Read up to the byte cap, leaving a code point that crosses it for the next page.
/// A byte beyond the cap distinguishes an exact fit from a truncated message.
fn utf8_prefix(bytes: &[u8], cap: usize) -> Result<(String, bool), std::str::Utf8Error> {
    let truncated = bytes.len() > cap;
    let prefix = &bytes[..bytes.len().min(cap)];
    let text = match std::str::from_utf8(prefix) {
        Ok(text) => text,
        Err(error) if truncated && error.error_len().is_none() => std::str::from_utf8(&prefix[..error.valid_up_to()])?,
        Err(error) => return Err(error),
    };
    Ok((text.to_owned(), truncated))
}
