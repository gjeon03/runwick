use super::{Dev, Engine, WorkingCopy, bare_repo, later, now, state};
use runwick_core::api::notes::{CreateNote, Note, UpdateNote};
use runwick_core::api::sync::SyncKind;
use rusqlite::params;
use uuid::Uuid;

pub(super) fn make_note(dev: &Dev, project_id: Option<Uuid>, title: &str, body: &str) -> Note {
    crate::notes::create(&dev.store, CreateNote { project_id, title: title.into(), body: body.into() }).unwrap()
}

fn edit_note(dev: &Dev, id: Uuid, body: &str) -> Note {
    let note = crate::notes::get(&dev.store, id).unwrap();
    crate::notes::update(
        &dev.store,
        UpdateNote { id, updated_at: note.updated_at, title: None, body: Some(body.into()), position: None },
    )
    .unwrap()
}

#[test]
fn note_sync_round_trips_global_and_project_notes_deletion_conflicts_and_restore() {
    use super::super::{kinds::notes::path_of, tombstones};
    use crate::notes;
    let (_repo, url) = bare_repo();
    let a = Dev::new("A");
    let b = Dev::new("B");
    let (project, _) = a.project("notes");
    let note = make_note(&a, Some(project), "첫째", "처음 본문");
    let second = make_note(&a, Some(project), "둘째", "별도 기록");
    let global = make_note(&a, None, "메모", "모든 프로젝트에서 보이는 본문");
    assert_eq!(notes::list(&b.store, None).unwrap()[0].id, global.id);
    a.connect(&url);
    assert!(a.sync().skipped.is_empty());
    let preview = b.connect(&url);
    assert_eq!(preview.new_here.iter().find(|k| k.kind == SyncKind::Notes).unwrap().count, 2);
    assert!(b.sync().skipped.is_empty());
    assert_eq!(notes::list(&b.store, Some(project)).unwrap(), vec![note.clone(), second.clone()]);
    assert_eq!(notes::list(&b.store, None).unwrap(), vec![global]);
    let left = edit_note(&a, note.id, "A의 변경");
    later();
    let right = edit_note(&b, note.id, "B의 변경");
    assert!(left.updated_at < right.updated_at);
    assert!(a.sync().skipped.is_empty());
    let merged = b.sync();
    assert!(merged.skipped.is_empty(), "{merged:?}");
    assert!(merged.conflicts.iter().any(|c| c.kind == SyncKind::Notes));
    assert_eq!(notes::get(&b.store, note.id).unwrap(), right);
    let conflict = b.conflicts().into_iter().find(|c| c.kind == SyncKind::Notes).unwrap();
    assert_eq!(conflict.project_id, Some(project));
    assert!(conflict.lost_text.contains("A의 변경"));
    assert!(a.sync().skipped.is_empty());
    assert_eq!(notes::get(&a.store, note.id).unwrap().body, "B의 변경");

    notes::delete(&b.store, note.id).unwrap();
    assert!(b.sync().skipped.is_empty());
    let path = path_of(Some(project), note.id);
    let files = b.remote_files();
    assert!(!files.contains(&path));
    assert!(files.contains(&tombstones::for_entity(&path).unwrap()));
    assert!(a.sync().skipped.is_empty());
    assert!(notes::get(&a.store, note.id).is_err());
    let c = Dev::new("C");
    c.connect(&url);
    assert!(c.sync().skipped.is_empty());
    assert_eq!(notes::list(&c.store, Some(project)).unwrap(), vec![second]);

    b.with_cx(|cx| super::super::kinds::conflicts::restore(cx, conflict.id)).unwrap();
    assert_eq!(notes::get(&b.store, note.id).unwrap().body, "A의 변경");
    assert!(b.sync().skipped.is_empty());
    assert!(a.sync().skipped.is_empty());
    assert_eq!(notes::get(&a.store, note.id).unwrap().body, "A의 변경");
}

#[test]
fn legacy_timeline_memo_sync_keeps_checklists_edits_and_deletions_separate() {
    use super::super::format::canonical;
    use super::super::kinds::timeline::memo_path;
    use crate::notes;
    use serde_json::json;
    let (_repo, url) = bare_repo();
    let a = Dev::new("A");
    let (project, _) = a.project("legacy");
    let path = memo_path(project);
    let push_old = |body: &str, item: &str| {
        a.push_raw(&[(
            path.clone(),
            canonical(&json!({
                "project_id": project, "memo": body, "items": [{"text": item, "done": true}], "updated_at": now(),
            })),
        )]);
    };
    a.connect(&url);
    assert!(a.sync().skipped.is_empty());
    push_old("이전 메모", "이전 일");
    let first = a.sync();
    assert!(first.skipped.is_empty(), "{first:?}");
    let id = notes::legacy_id(project);
    let original = notes::get(&a.store, id).unwrap();
    assert_eq!((original.title.as_str(), original.body.as_str(), original.position), ("메모", "이전 메모", 0));
    assert_eq!(serde_json::from_str::<serde_json::Value>(&a.remote_text(&path)).unwrap()["memo"], "이전 메모");
    edit_note(&a, id, "새 편집기의 메모");
    assert!(a.sync().skipped.is_empty());

    push_old("이전 메모", "체크리스트만 수정");
    assert!(a.sync().skipped.is_empty());
    assert_eq!(notes::get(&a.store, id).unwrap().body, "새 편집기의 메모");
    assert!(a.text("SELECT items FROM project_notes WHERE project_id = ?1", project).contains("체크리스트만 수정"));
    let ambiguous = a.conflicts();
    assert_eq!(ambiguous.len(), 1);
    assert!(ambiguous[0].lost_text.contains("이전 메모"));
    push_old("이전 메모", "오래된 본문을 다시 보낸 체크리스트 수정");
    assert!(a.sync().skipped.is_empty());
    assert_eq!(a.conflicts(), ambiguous);

    edit_note(&a, id, "이 기기의 겹친 편집");
    later();
    push_old("이전 버전의 실제 메모 편집", "또 다른 일");
    let changed = a.sync();
    assert!(changed.skipped.is_empty(), "{changed:?}");
    assert!(changed.conflicts.iter().any(|c| c.kind == SyncKind::Notes), "{changed:?}");
    assert_eq!(notes::get(&a.store, id).unwrap().body, "이전 버전의 실제 메모 편집");

    notes::delete(&a.store, id).unwrap();
    assert!(a.sync().skipped.is_empty());
    push_old("이전 버전의 실제 메모 편집", "삭제 후 체크리스트 수정");
    let b = Dev::new("B");
    b.connect(&url);
    let fresh = b.sync();
    assert!(fresh.skipped.is_empty(), "{fresh:?}");
    assert!(notes::get(&b.store, id).is_err());
    assert!(
        b.text("SELECT items FROM project_notes WHERE project_id = ?1", project).contains("삭제 후 체크리스트 수정")
    );
    assert!(a.sync().skipped.is_empty());
    assert!(notes::get(&a.store, id).is_err());

    push_old("삭제를 모른 채 쓴 새로운 내용", "남은 일");
    let changed = b.sync();
    assert!(changed.skipped.is_empty(), "{changed:?}");
    assert!(notes::get(&b.store, id).is_err());
    let conflict = b.conflicts().into_iter().find(|c| c.lost_text.contains("삭제를 모른 채 쓴 새로운 내용")).unwrap();
    assert_eq!(conflict.kind, SyncKind::Notes);
    b.with_cx(|cx| super::super::kinds::conflicts::restore(cx, conflict.id)).unwrap();
    assert_eq!(notes::get(&b.store, id).unwrap().body, "삭제를 모른 채 쓴 새로운 내용");
}

#[test]
fn note_deletion_preserves_both_directions_of_an_edit_without_a_merge_base() {
    use crate::notes;
    let (_repo, url) = bare_repo();
    let a = Dev::new("A");
    let b = Dev::new("B");
    let (project, _) = a.project("notes");
    let remote_removed = make_note(&a, Some(project), "원격 삭제", "공통 본문");
    let local_removed = make_note(&a, Some(project), "로컬 삭제", "공통 본문");
    let unchanged = make_note(&a, Some(project), "변경 없음", "공통 본문");
    a.connect(&url);
    assert!(a.sync().skipped.is_empty());
    b.connect(&url);
    assert!(b.sync().skipped.is_empty());

    edit_note(&a, local_removed.id, "원격에서 바꾼 본문");
    edit_note(&b, remote_removed.id, "로컬에서 바꾼 본문");
    later();
    notes::delete(&a.store, remote_removed.id).unwrap();
    notes::delete(&b.store, local_removed.id).unwrap();
    notes::delete(&a.store, unchanged.id).unwrap();
    state::set_base(&b.store, None).unwrap();

    assert!(a.sync().skipped.is_empty());
    // Keep the saved import while discarding the in-memory tally, as after an interruption
    // between importing the records and looking up conflict authors.
    let delta = b.remote_files();
    let origin = "refs/remotes/origin/main";
    let remote = b.git.read_at(&b.wc(), origin, &delta).unwrap();
    b.with_cx(|cx| {
        let wc = WorkingCopy { dir: b.wc(), branch: "main".into() };
        let engine = Engine { cx, git: &b.git, wc: &wc, step: &|_| {}, deadline: None };
        let input = super::super::import::Input {
            delta: &delta,
            based: &Default::default(),
            remote: &remote,
            origin: Some(origin),
            prefer: super::super::format::Prefer::Newer,
        };
        let mut tally = super::super::kinds::Tally::default();
        assert!(engine.import(&input, &mut tally).is_ok());
        assert!(tally.skipped.is_empty(), "{tally:?}");
        assert_eq!(tally.note_conflict_authors.len(), 2);
    });
    assert!(notes::list(&b.store, Some(project)).unwrap().is_empty());
    let conflicts = b.conflicts();
    assert_eq!(conflicts.len(), 2, "{conflicts:?}");
    assert!(conflicts.iter().any(|c| c.lost_here && c.lost_text.contains("로컬에서 바꾼 본문")));
    assert!(conflicts.iter().any(|c| !c.lost_here && c.lost_text.contains("원격에서 바꾼 본문")));
    assert!(b.sync().skipped.is_empty());
    assert_eq!(b.conflicts(), conflicts);
}

#[test]
fn note_deletion_ignores_legacy_source_metadata_when_comparing_the_base() {
    use super::super::format::canonical;
    use super::super::kinds::timeline::memo_path;
    use crate::notes;
    use serde_json::json;
    let (_repo, url) = bare_repo();
    let a = Dev::new("A");
    let b = Dev::new("B");
    let (project, _) = a.project("legacy");
    a.connect(&url);
    assert!(a.sync().skipped.is_empty());
    a.push_raw(&[(
        memo_path(project),
        canonical(&json!({
            "project_id": project, "memo": "원래 메모", "items": [], "updated_at": now(),
        })),
    )]);
    assert!(a.sync().skipped.is_empty());
    b.connect(&url);
    assert!(b.sync().skipped.is_empty());

    let id = notes::legacy_id(project);
    assert_eq!(notes::get(&b.store, id).unwrap().body, "원래 메모");
    notes::delete(&a.store, id).unwrap();
    assert!(a.sync().skipped.is_empty());
    let report = b.sync();
    assert!(report.skipped.is_empty(), "{report:?}");
    assert!(notes::get(&b.store, id).is_err());
    assert!(b.conflicts().is_empty(), "{report:?}");
}

#[test]
fn note_deletion_from_a_restored_backup_keeps_newer_remote_edits_for_review() {
    use crate::notes;
    let (_repo, url) = bare_repo();
    let a = Dev::new("A");
    let b = Dev::new("B");
    let (project, _) = a.project("notes");
    let note = make_note(&a, Some(project), "메모", "이전 내용");
    a.connect(&url);
    assert!(a.sync().skipped.is_empty());
    b.connect(&url);
    assert!(b.sync().skipped.is_empty());
    notes::delete(&b.store, note.id).unwrap();
    later();
    let newer = edit_note(&a, note.id, "백업 뒤에 다른 기기에서 편집한 원문");
    assert!(a.sync().skipped.is_empty());
    state::set_base(&b.store, None).unwrap();
    b.exec("INSERT INTO kv (key, value, updated_at) VALUES (?1, 'true', ?2)", params![state::K_RESTORED, now()]);
    assert!(b.sync().skipped.is_empty());
    assert!(notes::get(&b.store, note.id).is_err());
    let deleted = b.store.with(|c| notes::deletion(c, note.id)).unwrap().unwrap();
    assert!(deleted.at > newer.updated_at);
    assert!(b.conflicts().iter().any(|c| c.lost_text.contains(&newer.body)));
    assert!(a.sync().skipped.is_empty());
    assert!(notes::get(&a.store, note.id).is_err());
}

#[test]
fn note_legacy_projection_preserves_long_bodies_and_old_checklist_edits() {
    use super::super::format::canonical;
    use super::super::kinds::timeline::memo_path;
    use crate::notes;
    use serde_json::json;
    let (_repo, url) = bare_repo();
    let a = Dev::new("A");
    let (project, _) = a.project("legacy");
    let path = memo_path(project);
    let push_old = |body: &str, item: &str| {
        a.push_raw(&[(
            path.clone(),
            canonical(&json!({
                "project_id": project, "memo": body, "items": [{"text": item, "done": true}], "updated_at": now(),
            })),
        )]);
    };
    a.connect(&url);
    assert!(a.sync().skipped.is_empty());
    push_old("구버전 원문", "남은 일");
    assert!(a.sync().skipped.is_empty());
    let id = notes::legacy_id(project);
    let projection = "한".repeat(20_000);
    let full = format!("{projection}마지막 문단");
    edit_note(&a, id, &full);
    assert!(a.sync().skipped.is_empty());
    let file: serde_json::Value = serde_json::from_str(&a.remote_text(&path)).unwrap();
    assert_eq!(file["memo"], projection);

    push_old(&projection, "옛 체크리스트에서 완료");
    let report = a.sync();
    assert!(report.skipped.is_empty() && report.conflicts.is_empty(), "{report:?}");
    assert_eq!(notes::get(&a.store, id).unwrap().body, full);
    assert!(
        a.text("SELECT items FROM project_notes WHERE project_id = ?1", project).contains("옛 체크리스트에서 완료")
    );

    push_old("이전 버전에서 메모도 수정", "또 다른 체크리스트 편집");
    let report = a.sync();
    assert!(report.skipped.is_empty() && !report.conflicts.is_empty(), "{report:?}");
    assert_eq!(notes::get(&a.store, id).unwrap().body, full);
    assert!(a.conflicts().iter().any(|c| c.lost_text.contains("이전 버전에서 메모도 수정")));
    assert!(
        a.text("SELECT items FROM project_notes WHERE project_id = ?1", project).contains("또 다른 체크리스트 편집")
    );
}

#[test]
fn replayed_legacy_body_is_recoverable_without_a_base_or_with_an_older_clock() {
    use super::super::format::canonical;
    use super::super::kinds::timeline::memo_path;
    use crate::notes;
    use serde_json::json;
    for has_base in [false, true] {
        let (_repo, url) = bare_repo();
        let a = Dev::new("A");
        let b = Dev::new("B");
        let (project, _) = a.project("legacy");
        let path = memo_path(project);
        let push_old = |at: &str| {
            a.push_raw(&[(
                path.clone(),
                canonical(&json!({
                    "project_id": project, "memo": "이전 본문", "items": [], "updated_at": at,
                })),
            )]);
        };
        a.connect(&url);
        assert!(a.sync().skipped.is_empty());
        push_old("2020-01-02T00:00:00Z");
        assert!(a.sync().skipped.is_empty());
        let id = notes::legacy_id(project);
        edit_note(&a, id, "현행 본문");
        assert!(a.sync().skipped.is_empty());

        let replay_at = if has_base { "2020-01-01T00:00:00Z" } else { "2020-01-03T00:00:00Z" };
        push_old(replay_at);
        let dev = if has_base {
            &a
        } else {
            b.connect(&url);
            &b
        };
        let report = dev.sync();
        assert!(report.skipped.is_empty(), "{report:?}");
        assert_eq!(notes::get(&dev.store, id).unwrap().body, "현행 본문");
        let conflicts = dev.conflicts();
        assert_eq!(conflicts.len(), 1, "has_base={has_base}, conflicts={conflicts:?}");
        assert!(conflicts[0].lost_text.contains("이전 본문"));
    }
}

#[test]
fn note_conflict_list_fits_the_wire_and_restores_the_complete_body() {
    use super::super::format::canonical;
    use super::super::kinds::{conflicts, notes::path_of};
    use crate::notes;
    use runwick_core::rpc::{Message, ResBody};
    use runwick_core::wire::Frame;
    use serde_json::json;

    let dev = Dev::new("A");
    let (project, _) = dev.project("notes");
    let prefix = format!("{}한", "\0".repeat(3_999));
    let body = format!("{prefix}{}", "\0".repeat(notes::MAX_BODY - prefix.len()));
    let note = make_note(&dev, Some(project), "메모", &body);
    let found = conflicts::Found {
        kind: SyncKind::Notes,
        path: path_of(Some(project), note.id),
        title: note.title.clone(),
        lost: conflicts::Side::Local,
        content: canonical(&json!(note)),
    };
    dev.with_cx(|cx| {
        cx.store.tx(|c| conflicts::record(cx, c, &found, &(None, "B".into()))).unwrap();
    });
    edit_note(&dev, note.id, "현재 버전");
    let item = dev.conflicts().pop().unwrap();
    assert!(item.lost_text.starts_with(&format!("메모\n{prefix}\n\n미리보기 4,000자")));
    let response =
        Frame::Message(Message::Res { id: 1, body: ResBody::Ok(serde_json::to_value(vec![&item; 200]).unwrap()) });
    assert!(response.encode().is_ok());
    dev.with_cx(|cx| conflicts::restore(cx, item.id)).unwrap();
    assert_eq!(notes::get(&dev.store, note.id).unwrap().body, body);
}
