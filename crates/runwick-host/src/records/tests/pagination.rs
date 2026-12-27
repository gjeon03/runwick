use super::*;
use std::collections::HashSet;

fn insert(c: &rusqlite::Connection, source: Uuid, n: u32) -> rusqlite::Result<Uuid> {
    let id = Uuid::new_v4();
    c.execute(
        "INSERT INTO messages (id, session_id, project_id, workspace_id, provider_msg_id, seq, role, text, at, collected_at)
         SELECT ?1, session_id, project_id, workspace_id, ?2, ?3, role, '페이지 검증', at, collected_at FROM messages WHERE id=?4",
        rusqlite::params![id, format!("page-{n}"), n + 5, source],
    )?;
    Ok(id)
}

#[test]
fn all_page_boundaries_and_same_timestamp_peers_are_exhaustive() {
    for n in [0, 49, 50, 51, 500, 501, 1001] {
        let d = data();
        let ids =
            d.store.tx(|tx| (0..n).map(|i| insert(tx, d.ids[0], i)).collect::<rusqlite::Result<Vec<_>>>()).unwrap();
        let mut q = PageQuery {
            search: SearchQuery { text: "페이지".into(), limit: 50, ..Default::default() },
            after: None,
        };
        let mut seen = Vec::new();
        loop {
            let page = search::page::read(&d.store, &q).unwrap();
            assert!(page.hits.len() <= 50);
            seen.extend(page.hits.iter().map(|r| r.id));
            let Some(next) = page.next else { break };
            assert!(seen.len() < n as usize);
            if q.after.is_none() {
                // Delete the row pointed at by the cursor and insert a new row with the
                // exact same timestamp. Neither change should shift the other pages.
                d.store
                    .tx(|tx| {
                        tx.execute("DELETE FROM messages WHERE id=?1", [seen.last().unwrap()])?;
                        insert(tx, d.ids[0], n)?;
                        Ok(())
                    })
                    .unwrap();
            }
            q.after = Some(next);
        }
        assert_eq!(seen, ids.into_iter().rev().collect::<Vec<_>>(), "count {n}");
        assert_eq!(seen.iter().collect::<HashSet<_>>().len(), seen.len());
    }
}

#[test]
fn page_sends_snippets_and_flags_synced_copies() {
    let d = data();
    d.store
        .with(|c| {
            c.execute(
                "UPDATE sessions SET origin_host=?1, origin_device='B' WHERE id=?2",
                rusqlite::params![Uuid::new_v4(), d.codex],
            )
        })
        .unwrap();
    let q = PageQuery { search: SearchQuery { text: "만료".into(), ..Default::default() }, after: None };
    let page = search::page::read(&d.store, &q).unwrap();
    assert_eq!(page.hits.len(), 3);
    assert!(page.hits.iter().all(|r| r.original == (r.session_id != d.codex)));
    assert!(
        serde_json::to_value(page).unwrap()["hits"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r.get("text").is_none() && r.get("message").is_none())
    );
}

#[test]
fn deleting_the_highest_row_and_reusing_its_id_requires_a_fresh_page() {
    let d = data();
    let initial =
        d.store.tx(|tx| (0..3).map(|i| insert(tx, d.ids[0], i)).collect::<rusqlite::Result<Vec<_>>>()).unwrap();
    let mut q =
        PageQuery { search: SearchQuery { text: "페이지".into(), limit: 1, ..Default::default() }, after: None };
    let first = search::page::read(&d.store, &q).unwrap();
    assert_eq!(first.hits[0].id, initial[2]);
    q.after = first.next;
    let boundary = q.after.as_ref().unwrap().max_rid;
    d.store
        .tx(|tx| {
            tx.execute("DELETE FROM messages WHERE id=?1", [initial[2]])?;
            let new = insert(tx, d.ids[0], 3)?;
            tx.execute("UPDATE messages SET at='2026-01-01T00:00:00.000Z' WHERE id=?1", [new])?;
            assert_eq!(tx.query_row("SELECT rid FROM messages WHERE id=?1", [new], |r| r.get::<_, i64>(0))?, boundary);
            Ok(())
        })
        .unwrap();
    let next = search::page::read(&d.store, &q).unwrap();
    assert!(next.stale && next.hits.is_empty() && next.next.is_none());
    q.after = None;
    let fresh = search::page::read(&d.store, &q).unwrap();
    assert!(!fresh.stale);
    assert_eq!(fresh.hits[0].id, initial[1]);
}

#[test]
fn restoring_from_another_connection_keeps_the_read_snapshot_and_expires_the_live_cursor() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("live.db");
    let d = data_in(Store::open(&path).unwrap());
    let writer = Store::open(&path).unwrap();
    let backup = dir.path().join("backup");
    let restored_ids = data_in(Store::open(&backup.join("runwick.db")).unwrap()).ids;
    let mut q =
        PageQuery { search: SearchQuery { text: "만료".into(), limit: 1, ..Default::default() }, after: None };
    d.store
        .snapshot(|tx| {
            let first = search::page::read_snapshot(&d.store, tx, &q)?;
            assert_eq!(first.hits[0].id, d.ids[4]);
            q.after = first.next;
            crate::backup::restore::activate(&writer, &backup).unwrap();
            let next = search::page::read_snapshot(&d.store, tx, &q)?;
            assert!(!next.stale);
            assert_eq!(next.hits[0].id, d.ids[1]);
            Ok(())
        })
        .unwrap();
    let next = search::page::read(&d.store, &q).unwrap();
    assert!(next.stale && next.hits.is_empty() && next.next.is_none());
    q.after = None;
    let fresh = search::page::read(&d.store, &q).unwrap();
    assert_eq!(fresh.hits[0].id, restored_ids[4]);
    q.after = fresh.next;
    crate::backup::restore::activate(&writer, &backup).unwrap();
    assert!(search::page::read(&d.store, &q).unwrap().stale);
}

#[test]
fn searching_does_not_wait_for_another_writer() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("live.db");
    let d = data_in(Store::open(&path).unwrap());
    let q = PageQuery { search: SearchQuery { text: "만료".into(), limit: 1, ..Default::default() }, after: None };
    let writer = Store::open(&path).unwrap();
    let found = writer.tx(|_| search::page::read(&d.store, &q)).unwrap();
    assert_eq!(found.hits[0].id, d.ids[4]);
}

#[test]
fn existing_records_gain_a_generation_and_old_wire_cursors_expire() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old.db");
    let d = data_in(Store::open(&path).unwrap());
    let newest = d.ids[4];
    d.store
        .with(|c| {
            c.execute_batch(
                "DROP TRIGGER messages_search_generation;
         DROP TABLE record_search_state;
         DELETE FROM schema_migrations WHERE name='records_search_generation_1';",
            )
        })
        .unwrap();
    drop(d);
    let upgraded = Store::open(&path).unwrap();
    let mut q =
        PageQuery { search: SearchQuery { text: "만료".into(), limit: 1, ..Default::default() }, after: None };
    let first = search::page::read(&upgraded, &q).unwrap();
    let cursor = first.next.unwrap();
    assert_eq!(first.hits[0].id, newest);
    assert!(!cursor.generation.is_nil());
    let mut old = serde_json::to_value(cursor).unwrap();
    old.as_object_mut().unwrap().remove("generation");
    q.after = Some(serde_json::from_value(old).unwrap());
    let expired = search::page::read(&upgraded, &q).unwrap();
    assert!(expired.stale && expired.hits.is_empty());
    let mut old_page = serde_json::to_value(expired).unwrap();
    old_page.as_object_mut().unwrap().remove("stale");
    assert!(!serde_json::from_value::<SearchPage>(old_page).unwrap().stale);
}
