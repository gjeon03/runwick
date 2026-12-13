//! SQLite-backed Markdown notes and optimistic revisions.

use crate::host::Ctx;
use crate::router::Router;
use crate::store::{Migration, Store, db_err, ts_from_sql, ts_to_sql};
use runwick_core::Ts;
use runwick_core::api::notes::*;
use runwick_core::api::projects::{ById, ProjectId};
use runwick_core::rpc::{RpcError, codes, topic};
use rusqlite::{Connection, OptionalExtension, Row, params};
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub const MIGRATIONS: &[Migration] = &[
    (
        "notes_1",
        "CREATE TABLE notes (
        id BLOB NOT NULL PRIMARY KEY,
        project_id BLOB REFERENCES projects(id) ON DELETE CASCADE,
        title TEXT NOT NULL,
        body TEXT NOT NULL,
        position INTEGER NOT NULL,
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL,
        CHECK ((project_id IS NULL) = (id = X'6A5A08E8CC15402CA13E0F0B37DC669F'))
    );
    CREATE UNIQUE INDEX notes_global ON notes ((project_id IS NULL)) WHERE project_id IS NULL;
    CREATE INDEX notes_project_order ON notes (project_id, position, created_at, id);
    CREATE TABLE legacy_note_sources (
        project_id BLOB NOT NULL PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
        migration_body TEXT,
        body_hash TEXT,
        updated_at TEXT NOT NULL
    );
    CREATE TABLE notes_deleted (
        id BLOB NOT NULL PRIMARY KEY,
        project_id BLOB NOT NULL,
        deleted_at TEXT NOT NULL,
        body_hash TEXT,
        legacy_hash TEXT
    );
    -- Flip the high bit of the UUID version nibble. Every computer derives the
    -- same legacy note id and new v7 notes do not reuse former memo ids.
    INSERT INTO notes (id, project_id, title, body, position, created_at, updated_at)
    SELECT unhex(substr(hex(project_id), 1, 12)
                 || substr('89ABCDEF01234567', instr('0123456789ABCDEF', substr(hex(project_id), 13, 1)), 1)
                 || substr(hex(project_id), 14)),
           project_id, '메모', memo, 0, updated_at, updated_at
    FROM project_notes WHERE memo <> '';
    INSERT INTO legacy_note_sources (project_id, migration_body, updated_at)
    SELECT project_id, memo, updated_at FROM project_notes WHERE memo <> '';
    UPDATE project_notes SET memo = '' WHERE memo <> '';
    CREATE TRIGGER sync_n_notes_insert AFTER INSERT ON notes BEGIN
        UPDATE sync_changes SET n = n + 1 WHERE id = 1;
    END;
    CREATE TRIGGER sync_n_notes_update AFTER UPDATE ON notes BEGIN
        UPDATE sync_changes SET n = n + 1 WHERE id = 1;
    END;
    CREATE TRIGGER sync_n_notes_delete AFTER DELETE ON notes BEGIN
        UPDATE sync_changes SET n = n + 1 WHERE id = 1;
    END;",
    ),
    ("notes_2_deletion_content", "ALTER TABLE notes_deleted ADD COLUMN content_hash TEXT;"),
];

pub const TOPICS: &[&str] = &[topic::NOTES, topic::TIMELINE];
pub const MAX_TITLE: usize = 200;
pub const MAX_BODY: usize = 256 * 1024;
pub const GLOBAL_ID: Uuid = Uuid::from_u128(0x6a5a08e8_cc15_402c_a13e_0f0b37dc669f);
pub const DEFAULT_TITLE: &str = "메모";
const FIELDS: &str = "n.id, n.project_id, n.title, n.body, n.position, n.created_at, n.updated_at";
const LEGACY_MAX_CHARS: usize = 20_000;

pub fn register(r: &mut Router) {
    r.add::<NotesList, _, _>(|ctx: Ctx, p: ListNotes| async move {
        tokio::task::spawn_blocking(move || list_page(&ctx.host.store, p)).await.map_err(RpcError::internal)?
    });
    r.add::<NotesGet, _, _>(|ctx: Ctx, p: ById| async move {
        tokio::task::spawn_blocking(move || get(&ctx.host.store, p.id)).await.map_err(RpcError::internal)?
    });
    r.add::<NotesCreate, _, _>(|ctx: Ctx, p: CreateNote| async move {
        let host = ctx.host.clone();
        let note = tokio::task::spawn_blocking(move || create(&host.store, p)).await.map_err(RpcError::internal)??;
        ctx.host.bus.changed(TOPICS);
        Ok(note)
    });
    r.add::<NotesUpdate, _, _>(|ctx: Ctx, p: UpdateNote| async move {
        let host = ctx.host.clone();
        let note = tokio::task::spawn_blocking(move || update(&host.store, p)).await.map_err(RpcError::internal)??;
        ctx.host.bus.changed(TOPICS);
        Ok(note)
    });
    r.add::<NotesDelete, _, _>(|ctx: Ctx, p: ById| async move {
        let host = ctx.host.clone();
        tokio::task::spawn_blocking(move || delete(&host.store, p.id)).await.map_err(RpcError::internal)??;
        ctx.host.bus.changed(TOPICS);
        Ok(())
    });
}

pub fn legacy_id(project: ProjectId) -> Uuid {
    let mut bytes = *project.as_bytes();
    bytes[6] ^= 0x80;
    Uuid::from_bytes(bytes)
}

pub fn body_hash(body: &str) -> String {
    format!("{:x}", Sha256::digest(body.as_bytes()))
}

/// The older editor accepts at most this many characters in its checklist requests.
pub fn legacy_body(body: &str) -> &str {
    body.char_indices().nth(LEGACY_MAX_CHARS).map_or(body, |(end, _)| &body[..end])
}

/// Hash the user-editable fields, with UTF-8 byte lengths to delimit the two strings.
pub fn content_hash(note: &Note) -> String {
    let mut hash = Sha256::new();
    for text in [&note.title, &note.body] {
        hash.update((text.len() as u64).to_be_bytes());
        hash.update(text.as_bytes());
    }
    hash.update(note.position.to_be_bytes());
    format!("{:x}", hash.finalize())
}

fn millisecond_now() -> Ts {
    Ts::from_timestamp_millis(runwick_core::now().timestamp_millis()).unwrap_or(Ts::UNIX_EPOCH)
}

/// Every changed value must have a revision that is newer than the value a window just read.
pub fn next_revision(previous: Ts) -> Ts {
    let minimum = Ts::from_timestamp_millis(previous.timestamp_millis() + 1).unwrap_or(previous);
    minimum.max(millisecond_now())
}

pub fn validate(title: &str, body: &str) -> Result<(), RpcError> {
    if title.trim().is_empty() || title.chars().count() > MAX_TITLE {
        return Err(RpcError::invalid(format!("메모 제목은 1~{MAX_TITLE}자로 적어 주세요")));
    }
    if body.len() > MAX_BODY {
        return Err(RpcError::invalid("메모 본문은 256KiB까지 저장할 수 있어요"));
    }
    Ok(())
}

fn not_found() -> RpcError {
    RpcError::not_found("메모를 찾을 수 없어요")
}

fn from_row(r: &Row<'_>) -> rusqlite::Result<Note> {
    Ok(Note {
        id: r.get(0)?,
        project_id: r.get(1)?,
        title: r.get(2)?,
        body: r.get(3)?,
        position: r.get(4)?,
        created_at: ts_from_sql(&r.get::<_, String>(5)?),
        updated_at: ts_from_sql(&r.get::<_, String>(6)?),
    })
}

pub fn read(c: &Connection, id: Uuid) -> rusqlite::Result<Option<Note>> {
    c.query_row(&format!("SELECT {FIELDS} FROM notes n WHERE n.id = ?1"), [id], from_row).optional()
}

pub fn synced(c: &Connection) -> rusqlite::Result<Vec<Note>> {
    let condition = crate::sync::kinds::projects::SYNCED;
    let mut st = c.prepare(&format!(
        "SELECT {FIELDS} FROM notes n LEFT JOIN projects p ON p.id = n.project_id
         WHERE n.project_id IS NULL OR {condition}"
    ))?;
    st.query_map([], from_row)?.collect()
}

pub fn write(c: &Connection, note: &Note) -> rusqlite::Result<()> {
    c.execute(
        "INSERT INTO notes (id, project_id, title, body, position, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(id) DO UPDATE SET title = excluded.title, body = excluded.body,
            position = excluded.position, created_at = excluded.created_at, updated_at = excluded.updated_at",
        params![
            note.id,
            note.project_id,
            note.title,
            note.body,
            note.position,
            ts_to_sql(&note.created_at),
            ts_to_sql(&note.updated_at),
        ],
    )?;
    Ok(())
}

fn global(c: &Connection, init: Option<CreateNote>) -> rusqlite::Result<Note> {
    if let Some(note) = read(c, GLOBAL_ID)? {
        return Ok(note);
    }
    // A blank lazy memo is identical on every host and never wins over an actual edit.
    let (title, body, now) = init.map_or_else(
        || (DEFAULT_TITLE.into(), String::new(), Ts::UNIX_EPOCH),
        |p| (p.title, p.body, millisecond_now()),
    );
    let note = Note { id: GLOBAL_ID, project_id: None, title, body, position: 0, created_at: now, updated_at: now };
    write(c, &note)?;
    Ok(note)
}

fn project_exists(c: &Connection, project: ProjectId) -> rusqlite::Result<bool> {
    crate::sync::kinds::project_exists(c, project)
}

pub fn list(store: &Store, project: Option<ProjectId>) -> Result<Vec<Note>, RpcError> {
    list_range(store, project, 0, i64::MAX)
}

fn list_page(store: &Store, p: ListNotes) -> Result<Vec<Note>, RpcError> {
    let offset = i64::try_from(p.offset).unwrap_or(i64::MAX);
    let limit = p.limit.clamp(1, NOTES_PAGE_SIZE) as i64;
    list_range(store, p.project_id, offset, limit)
}

fn list_range(store: &Store, project: Option<ProjectId>, offset: i64, limit: i64) -> Result<Vec<Note>, RpcError> {
    let Some(project) = project else {
        if offset > 0 {
            return Ok(Vec::new());
        }
        return store.tx(|c| global(c, None).map(|note| vec![note])).map_err(db_err);
    };
    store
        .with(|c| {
            if !project_exists(c, project)? {
                return Ok(Err(RpcError::not_found("프로젝트를 찾을 수 없어요")));
            }
            let mut st = c.prepare(&format!(
                "SELECT {FIELDS} FROM notes n WHERE n.project_id = ?1
                 ORDER BY n.position, n.created_at, n.id LIMIT ?2 OFFSET ?3"
            ))?;
            Ok(Ok(st.query_map(params![project, limit, offset], from_row)?.collect::<rusqlite::Result<_>>()?))
        })
        .map_err(db_err)?
}

pub fn get(store: &Store, id: Uuid) -> Result<Note, RpcError> {
    store.with(|c| read(c, id)).map_err(db_err)?.ok_or_else(not_found)
}

pub fn create(store: &Store, p: CreateNote) -> Result<Note, RpcError> {
    validate(&p.title, &p.body)?;
    store
        .tx(|c| {
            let Some(project) = p.project_id else {
                return Ok(Ok(global(c, Some(p))?));
            };
            if !project_exists(c, project)? {
                return Ok(Err(RpcError::not_found("프로젝트를 찾을 수 없어요")));
            }
            let previous: Option<(i64, String)> = c
                .query_row(
                    "SELECT position, created_at FROM notes WHERE project_id = ?1
             ORDER BY position DESC, created_at DESC LIMIT 1",
                    [project],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let (position, now) = previous.map_or((0, millisecond_now()), |(position, at)| {
                let now = if position == i64::MAX { next_revision(ts_from_sql(&at)) } else { millisecond_now() };
                (position.saturating_add(1), now)
            });
            let note = Note {
                id: Uuid::now_v7(),
                project_id: Some(project),
                title: p.title,
                body: p.body,
                position,
                created_at: now,
                updated_at: now,
            };
            write(c, &note)?;
            Ok(Ok(note))
        })
        .map_err(db_err)?
}

pub fn update(store: &Store, p: UpdateNote) -> Result<Note, RpcError> {
    store
        .tx(|c| {
            let Some(current) = read(c, p.id)? else {
                return Ok(Err(not_found()));
            };
            if current.updated_at != p.updated_at {
                let mut error = RpcError::new(codes::CONFLICT, "다른 곳에서 메모를 바꿨어요");
                error.data = Some(serde_json::json!({ "current": current }));
                return Ok(Err(error));
            }
            let mut next = Note {
                title: p.title.unwrap_or_else(|| current.title.clone()),
                body: p.body.unwrap_or_else(|| current.body.clone()),
                position: p.position.unwrap_or(current.position),
                ..current.clone()
            };
            if let Err(error) = validate(&next.title, &next.body) {
                return Ok(Err(error));
            }
            if next != current {
                next.updated_at = next_revision(current.updated_at);
                if current.created_at == Ts::UNIX_EPOCH && current.project_id.is_none() {
                    next.created_at = next.updated_at;
                }
                write(c, &next)?;
            }
            Ok(Ok(next))
        })
        .map_err(db_err)?
}

#[derive(Debug, PartialEq, Eq)]
pub struct Deletion {
    pub at: Ts,
    pub body_hash: Option<String>,
    pub legacy_hash: Option<String>,
    pub content_hash: Option<String>,
}

pub fn deletion(c: &Connection, id: Uuid) -> rusqlite::Result<Option<Deletion>> {
    c.query_row("SELECT deleted_at, body_hash, legacy_hash, content_hash FROM notes_deleted WHERE id = ?1", [id], |r| {
        Ok(Deletion {
            at: ts_from_sql(&r.get::<_, String>(0)?),
            body_hash: r.get(1)?,
            legacy_hash: r.get(2)?,
            content_hash: r.get(3)?,
        })
    })
    .optional()
}

pub fn remember_deletion(c: &Connection, project: ProjectId, id: Uuid, deleted: &Deletion) -> rusqlite::Result<()> {
    c.execute(
        "INSERT INTO notes_deleted (id, project_id, deleted_at, body_hash, legacy_hash, content_hash)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(id) DO UPDATE SET deleted_at = excluded.deleted_at,
            body_hash = excluded.body_hash, legacy_hash = excluded.legacy_hash, content_hash = excluded.content_hash
         WHERE excluded.deleted_at >= notes_deleted.deleted_at",
        params![id, project, ts_to_sql(&deleted.at), deleted.body_hash, deleted.legacy_hash, deleted.content_hash],
    )?;
    Ok(())
}

pub fn legacy_source(c: &Connection, project: ProjectId) -> rusqlite::Result<Option<(String, Ts)>> {
    c.query_row(
        "SELECT migration_body, body_hash, updated_at FROM legacy_note_sources WHERE project_id = ?1",
        [project],
        |r| {
            let hash: Option<String> = r.get(1)?;
            let migration_body: Option<String> = r.get(0)?;
            let hash = hash.unwrap_or_else(|| body_hash(migration_body.as_deref().unwrap_or_default()));
            Ok((hash, ts_from_sql(&r.get::<_, String>(2)?)))
        },
    )
    .optional()
}

pub fn remember_legacy_source(c: &Connection, project: ProjectId, hash: &str, at: Ts) -> rusqlite::Result<()> {
    c.execute(
        "INSERT INTO legacy_note_sources (project_id, body_hash, updated_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(project_id) DO UPDATE SET migration_body = NULL,
            body_hash = excluded.body_hash, updated_at = excluded.updated_at
         WHERE excluded.updated_at >= legacy_note_sources.updated_at",
        params![project, hash, ts_to_sql(&at)],
    )?;
    Ok(())
}

pub fn delete(store: &Store, id: Uuid) -> Result<(), RpcError> {
    delete_revision(store, id, None)
}

/// [`delete`] that refuses (`CONFLICT`) a note whose revision is not `expected`, checked in the
/// same transaction as the delete.
pub fn delete_revision(store: &Store, id: Uuid, expected: Option<Ts>) -> Result<(), RpcError> {
    store
        .tx(|c| {
            let Some(note) = read(c, id)? else { return Ok(Err(not_found())) };
            if expected.is_some_and(|at| at != note.updated_at) {
                return Ok(Err(RpcError::new(codes::CONFLICT, "다른 곳에서 메모를 바꿨어요")));
            }
            let Some(project) = note.project_id else {
                return Ok(Err(RpcError::invalid("공용 메모는 삭제할 수 없어요")));
            };
            let at = next_revision(note.updated_at);
            let (body_hash, legacy_hash) = if id == legacy_id(project) {
                let source = legacy_source(c, project)?;
                if let Some((hash, at)) = &source {
                    remember_legacy_source(c, project, hash, *at)?;
                }
                (Some(body_hash(legacy_body(&note.body))), source.map(|(hash, _)| hash))
            } else {
                (None, None)
            };
            let content_hash = Some(content_hash(&note));
            remember_deletion(c, project, id, &Deletion { at, body_hash, legacy_hash, content_hash })?;
            c.execute("DELETE FROM notes WHERE id = ?1", [id])?;
            Ok(Ok(()))
        })
        .map_err(db_err)?
}

#[cfg(test)]
mod tests;
