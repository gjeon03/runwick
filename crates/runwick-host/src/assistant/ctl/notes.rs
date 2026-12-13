//! The person's notes (`ctl.notes`, `ctl.note_add`, `ctl.note_append`, `ctl.note_delete`).
//!
//! Notes are the person's own text, and the assistant may have read text with hidden
//! instructions. So it can only add to them: a new note in a project, or text after what a note
//! holds. Deleting always asks. Every text it reads passes the card filter, and the text it writes
//! is stored exactly as the card shows it.

use super::records::cut;
use crate::assistant::cards::{self, Done, one_line, shown};
use crate::assistant::{gate, refs};
use crate::host::{Ctx, Host};
use crate::notes;
use crate::router::Router;
use crate::store::Store;
use runwick_core::api::assistant::{CardKind, CardTarget};
use runwick_core::api::ctl::*;
use runwick_core::api::notes::{CreateNote, Note, UpdateNote};
use runwick_core::api::sessions::SessionId;
use runwick_core::rpc::{RpcError, codes};
use std::sync::Arc;
use uuid::Uuid;

/// Longest beginning of a body that a deletion card shows, in characters.
const SHOWN_BODY: usize = 2000;

pub(super) fn register(r: &mut Router) {
    gate::add::<CtlNotes, _, _>(r, |ctx: Ctx, _me, p: NotesIn| async move { list(&ctx.host.store, p) });
    gate::add::<CtlNoteAdd, _, _>(r, |ctx: Ctx, me, p: NoteAdd| async move { add(&ctx.host, me, p) });
    gate::add::<CtlNoteAppend, _, _>(r, |ctx: Ctx, me, p: NoteAppend| async move { append(&ctx.host, me, p) });
    gate::add::<CtlNoteDelete, _, _>(
        r,
        |ctx: Ctx, me, p: Target| async move { delete(&ctx.host, me, &p.target).await },
    );
}

/// A note as the commands print it. `project` is the note's project; a note of a place that
/// references cannot reach is not shown at all.
fn row(store: &Store, note: &Note) -> Result<NoteRow, RpcError> {
    let project = match note.project_id {
        Some(id) => Some(refs::project_in_reach(store, id)?.ok_or_else(|| RpcError::not_found(NO_NOTE))?),
        None => None,
    };
    let (body, cut) = cut(&note.body);
    Ok(NoteRow {
        reference: refs::note_ref(note.id),
        project: project.map(|p| refs::project_place(store, &p)),
        title: one_line(&note.title),
        body,
        cut,
        updated_at: note.updated_at,
    })
}

const NO_NOTE: &str = "메모를 찾을 수 없어요 / no such note";

/// What a card of a note leads to.
fn target_of(note: &Note) -> CardTarget {
    CardTarget { project_id: note.project_id, note_id: Some(note.id), ..Default::default() }
}

fn conflict() -> RpcError {
    RpcError::new(
        codes::CONFLICT,
        "메모가 그 사이에 바뀌었어요. 다시 읽고 해 주세요 / the note changed meanwhile; read it again and retry",
    )
}

fn publish(host: &Host) {
    host.bus.changed(notes::TOPICS);
}

/// The notes of one project in their order; without a project the shared note first, then those
/// of every project in reach.
fn list(store: &Store, p: NotesIn) -> Result<Vec<NoteRow>, RpcError> {
    let project = p.project.as_deref().map(str::trim).filter(|t| !t.is_empty());
    if let Some(reference) = project {
        let project = refs::find_project(store, reference)?;
        return notes::list(store, Some(project.id))?.iter().map(|n| row(store, n)).collect();
    }
    let mut rows: Vec<NoteRow> = notes::list(store, None)?.iter().map(|n| row(store, n)).collect::<Result<_, _>>()?;
    for project in refs::projects_in_reach(store)? {
        for note in notes::list(store, Some(project.id))? {
            rows.push(row(store, &note)?);
        }
    }
    Ok(rows)
}

fn add(host: &Host, me: SessionId, p: NoteAdd) -> Result<NoteRow, RpcError> {
    let store = &host.store;
    if p.project.trim().is_empty() {
        return Err(RpcError::invalid(
            "새 메모는 프로젝트에 만들어요. 공용 메모에는 note_append로 n:<메모>에 덧붙여 주세요 / a new note needs a project; append to the shared note (n:<note>) instead",
        ));
    }
    let project = refs::find_project(store, &p.project)?;
    let (title, body) = (shown(&p.title).trim().to_string(), shown(&p.body).trim().to_string());
    let note = notes::create(store, CreateNote { project_id: Some(project.id), title, body })?;
    publish(host);
    let out = row(store, &note)?;
    let summary = format!("메모 추가 · {}", out.title);
    cards::record(host, me, CardKind::NoteAdd, summary, Some(note.body.clone()), target_of(&note))
        .map_err(|e| card_missing(&note, e))?;
    Ok(out)
}

/// The note was changed, but no card tells the person.
fn card_missing(note: &Note, e: RpcError) -> RpcError {
    RpcError {
        message: format!(
            "메모는 바꿨지만 카드를 남기지 못했어요 / the note was changed, but its card could not be stored: {} ({})",
            refs::note_ref(note.id),
            e.message
        ),
        ..e
    }
}

fn append(host: &Host, me: SessionId, p: NoteAppend) -> Result<NoteRow, RpcError> {
    let store = &host.store;
    let text = shown(&p.text).trim().to_string();
    if text.is_empty() {
        return Err(RpcError::invalid("덧붙일 글이 비어 있어요 / there is no text to append"));
    }
    let found = refs::find_note(store, &p.target)?;
    let note = append_text(store, found.id, &text, || {})?;
    publish(host);
    let out = row(store, &note)?;
    let summary = format!("메모에 덧붙임 · {}", out.title);
    cards::record(host, me, CardKind::NoteAppend, summary, Some(text), target_of(&note))
        .map_err(|e| card_missing(&note, e))?;
    Ok(out)
}

/// Write the note's current body, a blank line and `text`. A note that changed between the read
/// and the write is read again once: both the person's edit and `text` stay. `between` runs after
/// each read (tests change the note there).
fn append_text(store: &Store, id: Uuid, text: &str, mut between: impl FnMut()) -> Result<Note, RpcError> {
    for _ in 0..2 {
        let note = notes::get(store, id)?;
        let body = if note.body.is_empty() { text.to_string() } else { format!("{}\n\n{text}", note.body) };
        between();
        let update = UpdateNote { id, updated_at: note.updated_at, title: None, body: Some(body), position: None };
        match notes::update(store, update) {
            // The error of a conflict carries the whole note, which is not for the assistant.
            Err(e) if e.code == codes::CONFLICT => {}
            other => return other,
        }
    }
    Err(conflict())
}

async fn delete(host: &Arc<Host>, me: SessionId, target: &str) -> Result<(), RpcError> {
    let store = &host.store;
    let note = refs::find_note(store, target)?;
    let Some(project) = note.project_id else {
        return Err(RpcError::invalid("공용 메모는 지울 수 없어요 / the shared note cannot be deleted"));
    };
    let place = refs::project_in_reach(store, project)?.map(|p| refs::project_place(store, &p));
    let shown_body = shown(&note.body);
    let body = match shown_body.char_indices().nth(SHOWN_BODY) {
        Some((at, _)) => format!("{} … ({}자 줄임)", &shown_body[..at], shown_body[at..].chars().count()),
        None => shown_body,
    };
    let title = one_line(&note.title);
    let detail = format!(
        "프로젝트: {}\n제목: {title}\n길이: {}자\n\n{body}",
        place.map_or_else(String::new, |p| p.label),
        note.body.chars().count()
    );
    let run = {
        let (host, id, seen) = (host.clone(), note.id, note.updated_at);
        async move {
            // Only the note the person was shown: it is refused when it changed since.
            notes::delete_revision(&host.store, id, Some(seen))?;
            publish(&host);
            Ok(Done::from(()))
        }
    };
    cards::confirmed(
        host,
        me,
        CardKind::NoteDelete,
        format!("메모 삭제 · {title}"),
        Some(detail),
        target_of(&note),
        run,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use runwick_core::rpc::codes;

    fn project(store: &Store) -> Uuid {
        let id = Uuid::now_v7();
        store
            .with(|c| {
                c.execute(
                    "INSERT INTO projects (id, name, root, created_at) VALUES (?1, 'notes', '/notes', ?2)",
                    rusqlite::params![id, crate::store::ts_to_sql(&runwick_core::now())],
                )
            })
            .unwrap();
        id
    }

    fn window_edit(store: &Store, id: Uuid, body: &str) {
        let note = notes::get(store, id).unwrap();
        let update =
            UpdateNote { id, updated_at: note.updated_at, title: None, body: Some(body.into()), position: None };
        notes::update(store, update).unwrap();
    }

    #[test]
    fn appending_to_a_note_edited_meanwhile_keeps_both_texts() {
        let store = Store::open_in_memory().unwrap();
        let project = project(&store);
        let create = CreateNote { project_id: Some(project), title: "메모".into(), body: "처음".into() };
        let note = notes::create(&store, create).unwrap();

        // The window edits once between the assistant's read and its write.
        let mut edits = 0;
        let out = append_text(&store, note.id, "비서 글", || {
            edits += 1;
            if edits == 1 {
                window_edit(&store, note.id, "처음\n창에서 쓴 글");
            }
        })
        .unwrap();
        assert_eq!(out.body, "처음\n창에서 쓴 글\n\n비서 글");
        assert_eq!(notes::get(&store, note.id).unwrap().body, out.body);

        // A second change in a row is an error, and writes nothing.
        let mut n = 0;
        let e = append_text(&store, note.id, "또 다른 글", || {
            n += 1;
            window_edit(&store, note.id, &format!("{}\n창 {n}", notes::get(&store, note.id).unwrap().body));
        })
        .unwrap_err();
        assert_eq!(e.code, codes::CONFLICT);
        assert!(e.data.is_none(), "the note itself is not in the error");
        assert!(!notes::get(&store, note.id).unwrap().body.contains("또 다른 글"));
    }
}
