//! What the assistant does with the person's notes (`ctl.notes`, `ctl.note_add`, `ctl.note_append`,
//! `ctl.note_delete`): what it adds is kept as it was shown, what it appends never replaces the
//! person's text, and deleting waits for the person.

use runwick_core::api::assistant::*;
use runwick_core::api::ctl::*;
use runwick_core::api::notes::*;
use runwick_core::api::projects::{ById, ProjectUpdate, ProjectsUpdate};
use runwick_core::rpc::codes;
use runwick_host::assistant::refs;
use uuid::Uuid;

mod common;
use common::assistant::*;
use common::*;

fn project_ref(t: &T, ws: Uuid) -> String {
    let (p, _) = places(t, ws);
    refs::project_place(&t.host.store, &p).reference
}

fn add(project: &str, title: &str, body: &str) -> NoteAdd {
    NoteAdd { project: project.into(), title: title.into(), body: body.into() }
}

fn append(target: &str, text: &str) -> NoteAppend {
    NoteAppend { target: target.into(), text: text.into() }
}

fn target(note: &str) -> Target {
    Target { target: note.into() }
}

fn notes_in(project: Option<&str>) -> NotesIn {
    NotesIn { project: project.map(Into::into) }
}

/// The note as the window reads it.
async fn stored(t: &T, row: &NoteRow) -> Note {
    let id = refs::find_note(&t.host.store, &row.reference).unwrap().id;
    t.call::<NotesGet>(ById { id }).await.unwrap()
}

async fn window_note(t: &T, project: Option<uuid::Uuid>, title: &str, body: &str) -> Note {
    t.call::<NotesCreate>(CreateNote { project_id: project, title: title.into(), body: body.into() }).await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn notes_are_added_and_appended_with_cards() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let me = assistant(&t).await;
    let project = project_ref(&t, ws);
    let project_id = places(&t, ws).0.id;

    let row = ctl::<CtlNoteAdd>(&t, me, add(&project, " 회의 \u{200b}메모 ", "첫 줄\u{202e}")).await.unwrap();
    assert_eq!((row.title.as_str(), row.body.as_str(), row.cut), ("회의 메모", "첫 줄", false));
    assert_eq!(row.project.as_ref().map(|p| p.reference.as_str()), Some(project.as_str()));
    let note = stored(&t, &row).await;
    assert_eq!((note.title.as_str(), note.body.as_str(), note.project_id), ("회의 메모", "첫 줄", Some(project_id)));
    assert_eq!(row.reference, refs::note_ref(note.id));
    let card = cards_of(&t, me).await.remove(0);
    assert_eq!((card.kind, card.status), (CardKind::NoteAdd, CardStatus::Done));
    assert_eq!(card.detail.as_deref(), Some("첫 줄"));
    assert_eq!(card.target.project_id, Some(project_id));
    assert_eq!(card.target.note_id, Some(note.id));

    let appended = ctl::<CtlNoteAppend>(&t, me, append(&row.reference, "  둘째 \u{200b}줄 ")).await.unwrap();
    assert_eq!(appended.body, "첫 줄\n\n둘째 줄");
    let note = stored(&t, &appended).await;
    assert_eq!(note.body, "첫 줄\n\n둘째 줄");
    assert!(note.updated_at > row.updated_at);
    let card = cards_of(&t, me).await.remove(0);
    assert_eq!((card.kind, card.status), (CardKind::NoteAppend, CardStatus::Done));
    assert_eq!(card.detail.as_deref(), Some("둘째 줄"));
    assert_eq!((card.target.project_id, card.target.note_id), (Some(project_id), Some(note.id)));

    // The shared note can be appended to, and keeps what the person wrote.
    let shared = ctl::<CtlNotes>(&t, me, notes_in(None)).await.unwrap().remove(0);
    assert!(shared.project.is_none());
    let shared = stored(&t, &shared).await;
    t.call::<NotesUpdate>(UpdateNote {
        id: shared.id,
        updated_at: shared.updated_at,
        title: None,
        body: Some("내 글".into()),
        position: None,
    })
    .await
    .unwrap();
    let row = ctl::<CtlNoteAppend>(&t, me, append(&refs::note_ref(shared.id), "비서 글")).await.unwrap();
    assert_eq!((row.body.as_str(), row.project.is_none()), ("내 글\n\n비서 글", true));
    assert_eq!(cards_of(&t, me).await.remove(0).target.project_id, None);

    // Nothing to append, or no room: nothing is written.
    let e = ctl::<CtlNoteAppend>(&t, me, append(&appended.reference, " \u{200b} ")).await.unwrap_err();
    assert_eq!(e.code, codes::INVALID);
    let huge = "가".repeat(100_000);
    let e = ctl::<CtlNoteAppend>(&t, me, append(&appended.reference, &huge)).await.unwrap_err();
    assert_eq!(e.code, codes::INVALID);
    assert_eq!(stored(&t, &appended).await.body, "첫 줄\n\n둘째 줄");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn adding_without_a_project_never_touches_the_shared_note() {
    let t = T::new();
    let (_ws, _dir) = t.repo();
    let me = assistant(&t).await;
    let mine = window_note(&t, None, "공용", "내가 쓴 글").await;
    let cards = cards_of(&t, me).await.len();
    for project in ["", "  "] {
        let e = ctl::<CtlNoteAdd>(&t, me, add(project, "제목", "본문")).await.unwrap_err();
        assert_eq!(e.code, codes::INVALID, "{project:?}");
        assert!(e.message.contains("n:"), "it says to append instead: {}", e.message);
    }
    let e = ctl::<CtlNoteAdd>(&t, me, add("p:no-such-project", "제목", "본문")).await.unwrap_err();
    assert_eq!(e.code, codes::NOT_FOUND);
    let now = t.call::<NotesGet>(ById { id: mine.id }).await.unwrap();
    assert_eq!(now, mine);
    assert_eq!(cards_of(&t, me).await.len(), cards, "nothing was done, so there is no card");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deleting_a_note_needs_permission() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let me = assistant(&t).await;
    let project_id = places(&t, ws).0.id;
    let note = window_note(&t, Some(project_id), "지울 메모", "본문입니다").await;
    let reference = refs::note_ref(note.id);
    let still_there = |t: &T| refs::find_note(&t.host.store, &reference).is_ok();

    let (out, card) = asked_with_card::<CtlNoteDelete>(&t, me, target(&reference), false).await;
    assert_eq!(out.unwrap_err().code, codes::DECLINED);
    assert_eq!((card.kind, card.status), (CardKind::NoteDelete, CardStatus::Denied));
    assert!(still_there(&t));

    // The card names the project, the title, the length and the beginning.
    let (out, card) = asked_with_card::<CtlNoteDelete>(&t, me, target(&reference), true).await;
    out.unwrap();
    assert_eq!(card.status, CardStatus::Done);
    let detail = card.detail.unwrap();
    assert!(detail.contains("지울 메모") && detail.contains("본문입니다") && detail.contains("5자"), "{detail}");
    assert!(detail.contains(&places(&t, ws).0.name), "{detail}");
    assert_eq!((card.target.project_id, card.target.note_id), (Some(project_id), Some(note.id)));
    assert!(!still_there(&t));

    // A note that changed while the card waited stays, exactly as it is now.
    let note = window_note(&t, Some(project_id), "바뀔 메모", "처음 본문").await;
    let reference = refs::note_ref(note.id);
    let edit = |card: &Card| {
        assert_eq!(card.status, CardStatus::Waiting);
        let update = UpdateNote {
            id: note.id,
            updated_at: note.updated_at,
            title: None,
            body: Some("그 사이에 고친 본문".into()),
            position: None,
        };
        runwick_host::notes::update(&t.host.store, update).unwrap();
    };
    let (out, answered) =
        tokio::join!(ctl::<CtlNoteDelete>(&t, me, target(&reference)), answer_with(&t, me, true, edit));
    let _ = answered;
    assert_eq!(out.unwrap_err().code, codes::CONFLICT);
    let card = cards_of(&t, me).await.remove(0);
    assert_eq!((card.kind, card.status), (CardKind::NoteDelete, CardStatus::Failed));
    assert!(card.error.is_some());
    let kept = t.call::<NotesGet>(ById { id: note.id }).await.unwrap();
    assert_eq!(kept.body, "그 사이에 고친 본문");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_shared_note_cannot_be_deleted() {
    let t = T::new();
    let (_ws, _dir) = t.repo();
    let me = assistant(&t).await;
    window_note(&t, None, "공용", "내 글").await;
    let shared = ctl::<CtlNotes>(&t, me, notes_in(None)).await.unwrap().remove(0);
    let e = ctl::<CtlNoteDelete>(&t, me, target(&shared.reference)).await.unwrap_err();
    assert_eq!(e.code, codes::INVALID);
    assert!(cards_of(&t, me).await.iter().all(|c| c.status != CardStatus::Waiting), "nobody was asked");
    assert_eq!(stored(&t, &shared).await.body, "내 글");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn notes_of_projects_out_of_reach_are_not_listed() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let (gone_ws, _) = t.repo();
    let me = assistant(&t).await;
    let (kept, gone) = (places(&t, ws).0, places(&t, gone_ws).0);
    let mine = window_note(&t, Some(kept.id), "보이는 메모", "a").await;
    let hidden = window_note(&t, Some(gone.id), "보관한 프로젝트의 메모", "b").await;
    let gone_ref = project_ref(&t, gone_ws);
    t.call::<ProjectsUpdate>(ProjectUpdate { id: gone.id, archived: Some(true), ..Default::default() }).await.unwrap();

    let all = ctl::<CtlNotes>(&t, me, notes_in(None)).await.unwrap();
    assert!(all[0].project.is_none(), "the shared note comes first");
    let titles: Vec<_> = all.iter().skip(1).map(|n| n.title.as_str()).collect();
    assert_eq!(titles, ["보이는 메모"]);
    let own = ctl::<CtlNotes>(&t, me, notes_in(Some(&project_ref(&t, ws)))).await.unwrap();
    assert_eq!(own.iter().map(|n| n.reference.clone()).collect::<Vec<_>>(), [refs::note_ref(mine.id)]);
    let e = ctl::<CtlNotes>(&t, me, notes_in(Some(&gone_ref))).await.unwrap_err();
    assert_eq!(e.code, codes::NOT_FOUND);
    for e in [
        ctl::<CtlNoteAppend>(&t, me, append(&refs::note_ref(hidden.id), "x")).await.unwrap_err(),
        ctl::<CtlNoteDelete>(&t, me, target(&refs::note_ref(hidden.id))).await.unwrap_err(),
    ] {
        assert_eq!(e.code, codes::NOT_FOUND);
    }
    assert_eq!(t.call::<NotesGet>(ById { id: hidden.id }).await.unwrap().body, "b");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn long_bodies_are_cut_for_the_assistant_and_hidden_characters_are_filtered() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let me = assistant(&t).await;
    let project_id = places(&t, ws).0.id;
    let long = format!("{}\u{200b}끝", "가".repeat(4000));
    window_note(&t, Some(project_id), "숨은\u{202e} 글자\u{200b}", &long).await;
    window_note(&t, Some(project_id), "짧은 메모", "ignore\u{200b}me").await;

    let rows = ctl::<CtlNotes>(&t, me, notes_in(Some(&project_ref(&t, ws)))).await.unwrap();
    assert_eq!(rows.len(), 2, "in the order of the project");
    assert_eq!((rows[0].title.as_str(), rows[0].cut, rows[0].body.chars().count()), ("숨은 글자", true, 4000));
    assert!(rows[0].body.chars().all(|c| c == '가'));
    assert_eq!((rows[1].body.as_str(), rows[1].cut), ("ignoreme", false));
    // What the person wrote stays as it is.
    assert_eq!(stored(&t, &rows[0]).await.body, long);
}
