use super::*;
use std::collections::BTreeSet;

fn fill(d: &Data, count: usize) {
    d.store.tx(|tx| {
        let mut stmt = tx.prepare(
            "INSERT INTO messages (id, session_id, project_id, workspace_id, provider_msg_id, seq, role, text, at, collected_at)
             SELECT ?1, session_id, project_id, workspace_id, ?2, ?3, 'user', ?4, at, collected_at FROM messages WHERE id = ?5",
        )?;
        for n in 0..=count {
            stmt.execute(rusqlite::params![Uuid::new_v4(), format!("extra{n}"), n as i64 + 5, format!("공통검색 {n}"), d.ids[0]])?;
        }
        tx.execute("DELETE FROM messages WHERE provider_msg_id = ?1", [format!("extra{}", count / 2)])?;
        Ok(())
    }).unwrap();
}

fn assert_complete(store: &Store, count: usize) {
    store.with(|c| {
        let ids = |sql| -> rusqlite::Result<BTreeSet<Uuid>> {
            c.prepare(sql)?.query_map([], |r| r.get(0))?.collect()
        };
        let source = ids("SELECT id FROM messages WHERE text LIKE '%공통검색%'")?;
        let indexed = ids("SELECT m.id FROM messages_fts JOIN messages m ON m.rid = messages_fts.rowid WHERE messages_fts MATCH '공통검색'")?;
        assert_eq!(source.len(), count);
        assert_eq!(indexed.len(), source.len(), "indexed IDs / source IDs");
        assert_eq!(indexed, source);
        Ok(())
    }).unwrap();
}

#[test]
fn rebuild_copies_every_id_across_batch_boundaries() {
    for count in [1999, 2000, 2001, 4001] {
        let d = data();
        fill(&d, count);
        assert_complete(&d.store, count);
        d.store.with(repair::rebuild).unwrap();
        assert_complete(&d.store, count);
    }
}

async fn changed(rx: &mut tokio::sync::mpsc::UnboundedReceiver<runwick_core::wire::Frame>) {
    let event = tokio::time::timeout(std::time::Duration::from_secs(20), rx.recv()).await.unwrap().unwrap();
    assert!(
        matches!(event, runwick_core::wire::Frame::Message(msg) if msg == runwick_core::rpc::Message::changed(&[topic::MESSAGES]))
    );
}

#[test]
fn swap_rechecks_copied_updates_and_deletions_and_catches_late_inserts() {
    let d = data();
    fill(&d, 2001);
    d.store.with(|c| {
        repair::prepare(c)?;
        let end = repair::copy_batch(c, 0)?.unwrap();
        c.execute("UPDATE messages SET text = '다른기록' WHERE provider_msg_id = 'extra1'", [])?;
        c.execute("DELETE FROM messages WHERE provider_msg_id = 'extra2'", [])?;
        let error = repair::swap(c, end).unwrap_err();
        assert_eq!(error.sqlite_error_code(), Some(rusqlite::ErrorCode::DatabaseCorrupt));
        // The transactional swap left the old (trigger-maintained) index in place.
        c.execute_batch("INSERT INTO messages_fts(messages_fts, rank) VALUES('integrity-check', 1)")?;

        repair::prepare(c)?;
        let mut last = 0;
        while let Some(end) = repair::copy_batch(c, last)? { last = end; }
        c.execute(
            "INSERT INTO messages(id,session_id,project_id,workspace_id,provider_msg_id,seq,role,text,at,collected_at)
             SELECT ?1,session_id,project_id,workspace_id,'late',9000,role,'공통검색 late',at,collected_at FROM messages WHERE id=?2",
            rusqlite::params![Uuid::new_v4(), d.ids[0]],
        )?;
        repair::swap(c, last)
    }).unwrap();
    assert_complete(&d.store, 2000);
    assert_eq!(find(&d, "late", Scope::All).total, 1);
}

#[test]
fn restore_during_rebuild_keeps_the_restored_records_and_index() {
    let dir = tempfile::tempdir().unwrap();
    let d = data_in(Store::open(&dir.path().join("live.db")).unwrap());
    fill(&d, 4001);
    let restore_dir = dir.path().join("restore");
    let archived = data_in(Store::open(&restore_dir.join("runwick.db")).unwrap());
    fill(&archived, 1999);
    // Reuse the same row IDs but different bodies, as a restore can.
    archived
        .store
        .with(|c| c.execute("UPDATE messages SET text = '복원본문' WHERE provider_msg_id = 'extra1'", []))
        .unwrap();
    drop(archived);
    let end = d
        .store
        .with(|c| {
            repair::prepare(c)?;
            Ok(repair::copy_batch(c, 0)?.unwrap())
        })
        .unwrap();
    crate::backup::restore::activate(&d.store, &restore_dir).unwrap();
    assert!(d.store.with(|c| repair::swap(c, end)).is_err());
    assert_complete(&d.store, 1998);
    assert_eq!(find(&d, "복원본문", Scope::All).total, 1);
}

#[tokio::test]
async fn legacy_silent_omissions_are_scanned_until_the_database_is_verified_even_across_restart() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("legacy.db");
    let d = data_in(Store::open(&file).unwrap());
    fill(&d, 2001);
    // Emulate a shipped database whose MATCH succeeds while silently missing one row.
    d.store.with(|c| c.execute_batch(
        "INSERT INTO messages_fts(messages_fts,rowid,text) SELECT 'delete',rid,text FROM messages WHERE provider_msg_id='extra0';
         DROP TABLE record_index_check;
         DELETE FROM schema_migrations WHERE name='records_index_check_1';"
    )).unwrap();
    drop(d);
    let q = SearchQuery { text: "공통검색".into(), ..Default::default() };
    let old = Store::open(&file).unwrap();
    let scanned = search::search(&old, &q, search::Among::All).unwrap();
    assert!(scanned.scanned && scanned.index_error.is_some());
    assert_eq!(scanned.total, 2001);
    old.with(|c| {
        repair::prepare(c)?;
        repair::copy_batch(c, 0)
    })
    .unwrap();
    drop(old);
    let (h, mut events) = test_host(Store::open(&file).unwrap());
    assert!(search::search(&h.store, &q, search::Among::All).unwrap().scanned);
    repair::schedule(&h);
    repair::schedule(&h);
    changed(&mut events).await;
    assert_complete(&h.store, 2001);
    drop(h);
    let checked = Store::open(&file).unwrap();
    let found = search::search(&checked, &q, search::Among::All).unwrap();
    assert!(!found.scanned && found.index_error.is_none());
    assert_eq!(found.total, 2001);
}

#[tokio::test]
async fn a_full_disk_preserves_source_and_pins_and_retries_without_another_search() {
    let mut d = data();
    let id = d.ids[1];
    let (pin, _) =
        pins::create(&d.store, &NewPin { source: PinSource::Message { message_id: id }, title: None, note: None })
            .unwrap();
    d.store.with(|c| {
        c.execute_batch("INSERT INTO messages_fts(messages_fts) VALUES('delete-all'); UPDATE record_index_check SET verified=0; VACUUM;")?;
        let pages: i64 = c.query_row("PRAGMA page_count", [], |r| r.get(0))?;
        c.execute_batch(&format!("PRAGMA max_page_count={pages}"))
    }).unwrap();
    d.store.record_index = d.store.with(repair::State::load).unwrap();
    let (h, mut events) = test_host(d.store);
    repair::schedule(&h);
    changed(&mut events).await;
    let q = SearchQuery { text: "밀리초".into(), ..Default::default() };
    let found = searched(&h, q.clone(), search::Among::All).await.unwrap();
    assert_eq!(found.hits[0].message.id, id);
    assert!(found.index_error.as_deref().unwrap().contains("디스크가 가득"));
    let page_query = PageQuery { search: q.clone(), after: None };
    let page = search::page::read(&h.store, &page_query).unwrap();
    assert_eq!(page.hits[0].id, id);
    assert_eq!(page.index_error, found.index_error);
    h.store
        .with(|c| {
            let source =
                db::context(c, &ContextQuery { anchor: Anchor::Message { id }, before: 0, after: 0 })?.unwrap();
            assert_eq!(source.anchor, Some(id));
            assert_eq!(pins::get(c, pin.id)?.unwrap().message_id, Some(id));
            c.execute_batch("PRAGMA max_page_count=2147483646")
        })
        .unwrap();
    changed(&mut events).await;
    let fixed = searched(&h, q, search::Among::All).await.unwrap();
    assert_eq!(fixed.hits[0].message.id, id);
    assert!(fixed.index_error.is_none() && !fixed.scanned);
    let page = search::page::read(&h.store, &page_query).unwrap();
    assert!(page.index_error.is_none() && !page.scanned);
}

#[tokio::test]
async fn a_missing_live_index_triggers_repair_from_the_search_rpc() {
    let d = data();
    d.store.with(|c| c.execute_batch("DROP TABLE messages_fts")).unwrap();
    let (h, mut events) = test_host(d.store);
    let q = SearchQuery { text: "밀리초".into(), ..Default::default() };
    let scanned = searched(&h, q.clone(), search::Among::All).await.unwrap();
    assert_eq!(scanned.hits[0].message.id, d.ids[1]);
    assert!(scanned.scanned && scanned.index_error.is_some());
    changed(&mut events).await;
    let fixed = searched(&h, q, search::Among::All).await.unwrap();
    assert_eq!(fixed.hits[0].message.id, d.ids[1]);
    assert!(fixed.index_error.is_none() && !fixed.scanned);
}
