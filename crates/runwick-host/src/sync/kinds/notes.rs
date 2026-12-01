//! One shared JSON file per note, and durable tombstones for deleted project notes.

use super::conflicts::{Found, Side};
use super::{Tally, opt_str};
use crate::notes::{self, DEFAULT_TITLE, Deletion, GLOBAL_ID};
use crate::store::{ts_from_sql, ts_to_sql};
use crate::sync::format::{Prefer, canonical, ts_field};
use runwick_core::api::notes::Note;
use runwick_core::api::sync::SyncKind;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use uuid::Uuid;

pub const DIR: &str = "notes";

pub fn path_of(project: Option<Uuid>, id: Uuid) -> String {
    let scope = project.map_or_else(|| "global".into(), |p| p.to_string());
    format!("{DIR}/{scope}/{id}.json")
}

pub fn parse_path(path: &str) -> Option<(Option<Uuid>, Uuid)> {
    let (scope, file) = path.strip_prefix("notes/")?.split_once('/')?;
    let project = if scope == "global" { None } else { Some(scope.parse().ok()?) };
    let id: Uuid = file.strip_suffix(".json")?.parse().ok()?;
    if project.is_none() != (id == GLOBAL_ID) || path != path_of(project, id) {
        return None;
    }
    Some((project, id))
}

pub fn render(c: &Connection, out: &mut BTreeMap<String, Value>) -> rusqlite::Result<()> {
    for note in notes::synced(c)? {
        let mut value = json!(note);
        if let Some(project) = note.project_id.filter(|p| notes::legacy_id(*p) == note.id)
            && let Some((hash, at)) = notes::legacy_source(c, project)?
        {
            value["legacy_source"] = json!({ "body_hash": hash, "updated_at": at });
        }
        out.insert(path_of(note.project_id, note.id), value);
    }
    Ok(())
}

pub fn parse_record(path: &str, v: &Value) -> Result<Note, String> {
    let (project, id) = parse_path(path).ok_or("메모 파일 경로가 올바르지 않아요")?;
    let mut note: Note = serde_json::from_value(v.clone()).map_err(|_| "메모 내용을 읽지 못했어요")?;
    if note.id != id || note.project_id != project {
        return Err("메모 파일과 기록의 정보가 서로 달라요".into());
    }
    note.created_at = note.created_at.min(note.updated_at);
    notes::validate(&note.title, &note.body).map_err(|e| e.message)?;
    Ok(note)
}

pub fn apply(c: &Connection, path: &str, merged: Option<&Value>) -> Result<(), String> {
    // Removal is applied from its tombstone, which carries the deletion revision.
    let Some(v) = merged else { return Ok(()) };
    let mut note = parse_record(path, v)?;
    let db = |e: rusqlite::Error| e.to_string();
    if let Some(project) = note.project_id
        && !super::project_exists(c, project).map_err(db)?
    {
        return Err("프로젝트가 아직 없어요".into());
    }
    if notes::deletion(c, note.id).map_err(db)?.is_some_and(|d| d.at >= note.updated_at) {
        return Ok(());
    }
    if let Some(project) = note.project_id.filter(|p| notes::legacy_id(*p) == note.id)
        && let Some(source) = v.get("legacy_source")
        && let (Some(hash), Some(at)) = (read_hash(source, "body_hash"), ts_field(source, "updated_at"))
    {
        notes::remember_legacy_source(c, project, &hash, at).map_err(db)?;
    }
    if let Some(current) = notes::read(c, note.id).map_err(db)? {
        if current.project_id != note.project_id {
            return Err("다른 프로젝트에서 같은 메모 id를 쓰고 있어요".into());
        }
        if current.updated_at >= note.updated_at {
            note.updated_at = current.updated_at;
            if current == note {
                return Ok(());
            }
            note.updated_at = notes::next_revision(current.updated_at);
        }
    }
    notes::write(c, &note).map_err(db)?;
    c.execute("DELETE FROM notes_deleted WHERE id = ?1", [note.id]).map_err(db)?;
    Ok(())
}

pub fn stamp_restore(c: &Connection, path: &str, v: &mut Value) -> Result<(), String> {
    let note = parse_record(path, v)?;
    let db = |e: rusqlite::Error| e.to_string();
    let current = notes::read(c, note.id).map_err(db)?.map(|n| n.updated_at);
    let deleted = notes::deletion(c, note.id).map_err(db)?.map(|d| d.at);
    let previous = current.max(deleted).map_or(note.updated_at, |at| at.max(note.updated_at));
    v["updated_at"] = json!(notes::next_revision(previous));
    Ok(())
}

pub fn restore_legacy(c: &Connection, project: Uuid, body: &str) -> Result<Option<Note>, String> {
    let id = notes::legacy_id(project);
    let path = path_of(Some(project), id);
    let current = notes::read(c, id).map_err(|e| e.to_string())?;
    let at = runwick_core::now();
    let mut note = current.clone().unwrap_or(Note {
        id,
        project_id: Some(project),
        title: DEFAULT_TITLE.into(),
        body: String::new(),
        position: 0,
        created_at: at,
        updated_at: at,
    });
    note.body = body.into();
    let mut v = json!(note);
    stamp_restore(c, &path, &mut v)?;
    apply(c, &path, Some(&v))?;
    Ok(current.filter(|n| n.body != body))
}

pub fn deletions(c: &Connection) -> rusqlite::Result<Vec<(String, Deletion)>> {
    let mut st =
        c.prepare("SELECT project_id, id, deleted_at, body_hash, legacy_hash, content_hash FROM notes_deleted")?;
    st.query_map([], |r| {
        Ok((
            path_of(Some(r.get(0)?), r.get(1)?),
            Deletion {
                at: ts_from_sql(&r.get::<_, String>(2)?),
                body_hash: r.get(3)?,
                legacy_hash: r.get(4)?,
                content_hash: r.get(5)?,
            },
        ))
    })?
    .collect()
}

pub fn deletion_value(deleted: &Deletion, device: &str) -> Value {
    let mut v = json!({ "deleted_at": ts_to_sql(&deleted.at), "device": device });
    if let Some(hash) = &deleted.body_hash {
        v["body_hash"] = json!(hash);
    }
    if let Some(hash) = &deleted.legacy_hash {
        v["legacy_hash"] = json!(hash);
    }
    if let Some(hash) = &deleted.content_hash {
        v["content_hash"] = json!(hash);
    }
    v
}

pub fn parse_deletion(raw: &[u8]) -> Option<Deletion> {
    let v = crate::sync::format::parse(raw)?;
    Some(Deletion {
        at: ts_field(&v, "deleted_at")?,
        body_hash: read_hash(&v, "body_hash"),
        legacy_hash: read_hash(&v, "legacy_hash"),
        content_hash: read_hash(&v, "content_hash"),
    })
}

fn read_hash(v: &Value, key: &str) -> Option<String> {
    opt_str(v, key).filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
}

pub fn deletion_discards_content(path: &str, note: &Note, base: Option<&Value>, deleted: &Deletion) -> bool {
    let matches_base = base.and_then(|old| parse_record(path, old).ok()).is_some_and(|old| same_fields(&old, note));
    let matches_deletion = deleted.content_hash.as_ref().is_some_and(|hash| *hash == notes::content_hash(note));
    !matches_base && !matches_deletion
}

pub(super) fn same_fields(a: &Note, b: &Note) -> bool {
    a.title == b.title && a.body == b.body && a.position == b.position
}

pub fn apply_deletion(
    c: &Connection,
    path: &str,
    deleted: &Deletion,
    base: Option<&Value>,
    prefer: Prefer,
    tally: &mut Tally,
) -> Result<(), String> {
    let (Some(project), id) = parse_path(path).ok_or("메모 삭제 파일 경로가 올바르지 않아요")? else {
        return Err("공용 메모는 삭제할 수 없어요".into());
    };
    let db = |e: rusqlite::Error| e.to_string();
    if let Some(mut current) = notes::read(c, id).map_err(db)? {
        if current.project_id != Some(project) {
            return Err("다른 프로젝트에서 같은 메모 id를 쓰고 있어요".into());
        }
        if current.updated_at > deleted.at {
            return Ok(());
        }
        if prefer == Prefer::Local {
            current.updated_at = notes::next_revision(deleted.at);
            notes::write(c, &current).map_err(db)?;
            return Ok(());
        }
        if deletion_discards_content(path, &current, base, deleted) {
            lost(tally, path, &current, Side::Local, "다른 컴퓨터의 삭제를 적용했어요");
        }
        c.execute("DELETE FROM notes WHERE id = ?1", [id]).map_err(db)?;
        tally.imported(SyncKind::Notes, notes::TOPICS);
    }
    notes::remember_deletion(c, project, id, deleted).map_err(db)
}

/// Import edits made by an older client to the memo field of the checklist file.
pub fn apply_legacy(
    c: &Connection,
    project: Uuid,
    base: Option<&Value>,
    remote: &Value,
    prefer: Prefer,
    tally: &mut Tally,
) -> Result<(), String> {
    let Some(body) = remote.get("memo").and_then(Value::as_str) else {
        return Ok(());
    };
    let at = ts_field(remote, "updated_at").ok_or("메모 시각 형식이 아니에요")?.min(runwick_core::now());
    notes::validate(DEFAULT_TITLE, body).map_err(|e| e.message)?;
    let db = |e: rusqlite::Error| e.to_string();
    if !super::project_exists(c, project).map_err(db)? {
        return Err("프로젝트가 아직 없어요".into());
    }
    let id = notes::legacy_id(project);
    let path = path_of(Some(project), id);
    let current = notes::read(c, id).map_err(db)?;
    let deleted = notes::deletion(c, id).map_err(db)?;
    let source = notes::legacy_source(c, project).map_err(db)?;
    let hash = notes::body_hash(body);
    let prior_body = base.and_then(|v| v.get("memo")).and_then(Value::as_str);
    if (current.is_some() || deleted.is_some()) && prior_body == Some(body) {
        return Ok(());
    }
    if current.is_none() && body.is_empty() {
        return Ok(());
    }

    let mut incoming = current.clone().unwrap_or(Note {
        id,
        project_id: Some(project),
        title: DEFAULT_TITLE.into(),
        body: String::new(),
        position: 0,
        created_at: at,
        updated_at: at,
    });
    incoming.body = body.into();
    incoming.updated_at = at.max(incoming.created_at);

    if let Some(deleted) = deleted {
        if deleted.body_hash.as_ref() == Some(&hash) || deleted.legacy_hash.as_ref() == Some(&hash) {
            return Ok(());
        }
        lost(tally, &path, &incoming, Side::Remote, "삭제된 메모에 다른 컴퓨터가 쓴 내용이 있어요");
        return Ok(());
    }

    if let Some(current) = current {
        let projected = notes::legacy_body(&current.body);
        if source.as_ref().is_some_and(|(old, _)| old == &hash) {
            // A repeated legacy body may be an intentional revert, even without a shared revision.
            if body != projected {
                lost(tally, &path, &incoming, Side::Remote, "이전 버전에서 다시 보낸 메모 내용을 보관했어요");
            }
            return Ok(());
        }
        if projected != current.body {
            if body != projected {
                lost(tally, &path, &incoming, Side::Remote, "이전 버전의 메모 편집을 보관했어요");
                notes::remember_legacy_source(c, project, &hash, at).map_err(db)?;
            }
            return Ok(());
        }
        let local_is_base = match prior_body {
            Some(base) => current.body == base,
            None => source.as_ref().is_some_and(|(hash, _)| hash == &notes::body_hash(&current.body)),
        };
        if current.body == body {
            notes::remember_legacy_source(c, project, &hash, at).map_err(db)?;
            return Ok(());
        }
        if !local_is_base {
            if prefer == Prefer::Local || at <= current.updated_at {
                lost(tally, &path, &incoming, Side::Remote, "이 컴퓨터에서 쓴 메모를 뒀어요");
                notes::remember_legacy_source(c, project, &hash, at).map_err(db)?;
                return Ok(());
            }
            lost(tally, &path, &current, Side::Local, "다른 컴퓨터에서 쓴 메모를 뒀어요");
        }
        incoming.updated_at = incoming.updated_at.max(notes::next_revision(current.updated_at));
    }
    notes::write(c, &incoming).map_err(db)?;
    notes::remember_legacy_source(c, project, &hash, at).map_err(db)?;
    c.execute("DELETE FROM notes_deleted WHERE id = ?1", [id]).map_err(db)?;
    tally.imported(SyncKind::Notes, notes::TOPICS);
    Ok(())
}

pub(crate) fn lost(tally: &mut Tally, path: &str, note: &Note, side: Side, resolution: &str) {
    tally.found.push(Found {
        kind: SyncKind::Notes,
        path: path.into(),
        title: note.title.clone(),
        lost: side,
        content: canonical(&json!(note)),
    });
    tally.conflict(SyncKind::Notes, &note.title, format!("{resolution} · 다른 내용은 '겹친 변경'에 있어요"));
}
