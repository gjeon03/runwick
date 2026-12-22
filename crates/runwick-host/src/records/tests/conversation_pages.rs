use super::*;
use crate::records::conversation::{ANSWER_BYTES, PREVIEW_BYTES, ROWS, TEXT_BYTES, page, select, text};
use runwick_core::rpc::codes;
use rusqlite::params;

#[test]
fn dialogue_keyset_keeps_tied_sequences_and_skips_tools_and_sidechains() {
    let d = data();
    let added = ROWS * 2 + 1;
    let mut expected = vec![d.ids[0], d.ids[1], d.ids[3]];
    d.store.with(|c| {
        let mut ins = c.prepare(
            "INSERT INTO messages(id,session_id,project_id,workspace_id,provider_msg_id,seq,role,text,at,collected_at,sidechain)
             SELECT ?1,session_id,project_id,workspace_id,?2,10,?3,'body',at,collected_at,?4 FROM messages WHERE id=?5"
        )?;
        for n in 1..=added {
            let id = Uuid::from_u128(n as u128);
            ins.execute(params![id,format!("tie{n}"),"user",false,d.ids[0]])?;
            expected.push(id);
        }
        for (provider, role, sidechain) in [("child","assistant",true),("tool","tool",false)] {
            ins.execute(params![Uuid::new_v4(),provider,role,sidechain,d.ids[0]])?;
        }
        let mut plan = c.prepare(&format!("EXPLAIN QUERY PLAN {}", select(true)))?;
        let steps = plan.query_map(params![d.session,25,None::<String>,10,d.ids[0]], |row| row.get::<_,String>(3))?
            .collect::<Result<Vec<_>,_>>()?;
        assert!(steps.iter().any(|line| line.contains("SEARCH messages USING INDEX messages_conversation_order") && line.contains("seq,id")), "{steps:?}");
        assert!(!steps.iter().any(|line| line.contains("TEMP B-TREE")), "{steps:?}");
        Ok(())
    }).unwrap();
    let mut q = ConversationQuery { session_id: d.session, before: None, until: None };
    let mut ids = Vec::new();
    loop {
        let chunk = page(&d.store, &q).unwrap();
        assert!(!chunk.messages.is_empty() && chunk.messages.len() <= ROWS);
        let first = &chunk.messages[0];
        q.before = Some(ConversationCursor { seq: first.seq, id: first.id });
        let mut older: Vec<_> = chunk.messages.into_iter().map(|row| row.id).collect();
        older.append(&mut ids);
        ids = older;
        if !chunk.has_older {
            break;
        }
    }
    assert_eq!(ids, expected);
    assert!(page(&d.store, &q).unwrap().messages.is_empty());
    assert_eq!(
        page(&d.store, &ConversationQuery { session_id: Uuid::nil(), before: None, until: None }).unwrap_err().code,
        codes::NOT_FOUND
    );
}

#[test]
fn previews_and_explicit_body_reads_round_trip_unicode_nul_and_large_pastes() {
    let d = data();
    // Place a four-byte character across the preview cutoff. Include a NUL and
    // continue for multiple body pages; SQLite's character substr stops at NUL.
    let body = format!("{}📌\0{}", "a".repeat(PREVIEW_BYTES - 1), "후속📚".repeat(TEXT_BYTES / 2));
    let source = d.ids[0];
    d.store
        .with(|c| {
            c.execute("UPDATE messages SET text=?1 WHERE id=?2", params![body, source])?;
            c.execute("UPDATE messages SET text='' WHERE id=?1", [d.ids[1]])?;
            c.execute("UPDATE messages SET sidechain=1 WHERE id=?1", [d.ids[3]])?;
            Ok(())
        })
        .unwrap();
    let preview = page(&d.store, &ConversationQuery { session_id: d.session, before: None, until: None }).unwrap();
    assert_eq!(preview.messages.len(), 2);
    assert_eq!(preview.messages[0].text.len(), PREVIEW_BYTES - 1);
    assert!(preview.messages[0].truncated);
    assert_eq!(preview.messages[1].text, "");
    assert!(!preview.messages[1].truncated);
    let read = |id, offset| text(&d.store, &MessageTextQuery { id, session_id: d.session, offset });
    for prefix in ["", preview.messages[0].text.as_str()] {
        let mut full = prefix.to_owned();
        loop {
            let chunk = read(source, full.len() as u64).unwrap();
            assert!(chunk.text.len() <= TEXT_BYTES);
            full.push_str(&chunk.text);
            if let Some(next) = chunk.next_offset {
                assert!(!chunk.text.is_empty());
                assert_eq!(next, full.len() as u64);
            } else {
                break;
            }
        }
        assert_eq!(full, body);
    }
    assert_eq!(read(source, body.len() as u64).unwrap(), MessageTextPage { text: String::new(), next_offset: None });
    assert_eq!(read(d.ids[1], 0).unwrap().text, "");
    for bad in [PREVIEW_BYTES as u64, body.len() as u64 + 1, u64::MAX] {
        assert_eq!(read(source, bad).unwrap_err().code, codes::INVALID);
    }
    for hidden_or_foreign in [d.ids[2], d.ids[3], d.ids[4], Uuid::nil()] {
        assert_eq!(read(hidden_or_foreign, 0).unwrap_err().code, codes::NOT_FOUND);
    }
}

#[tokio::test]
async fn a_paste_larger_than_a_wire_frame_is_readable_in_bounded_window_responses() {
    use runwick_core::rpc::{Message as RpcMessage, Method, ResBody};
    use runwick_core::wire::{Frame, MAX_FRAME};
    use std::sync::atomic::Ordering;

    let d = data();
    // FTS stops at the leading NUL. The UTF-8 source still stores the entire paste.
    let source_bytes = MAX_FRAME as i64 + 17;
    d.store
        .with(|c| {
            c.execute(
                "UPDATE messages SET text=char(0) || hex(zeroblob(?2)) WHERE id=?1",
                params![d.ids[0], (source_bytes - 1) / 2],
            )
        })
        .unwrap();
    let (host, _events) = test_host(d.store);
    let ctx = Ctx { client: host.bus.get(1).unwrap(), host };
    let mut router = Router::default();
    register(&mut router);
    let page = serde_json::json!({"session_id":d.session});
    let end = serde_json::json!({"session_id":d.session,"id":d.ids[0],"offset":source_bytes - 7});
    for (name, query) in [(RecordsConversationPage::NAME, &page), (RecordsMessageTextPage::NAME, &end)] {
        assert_eq!(router.dispatch(ctx.clone(), name, query.clone()).await.unwrap_err().code, codes::DENIED);
    }
    ctx.client.interactive.store(true, Ordering::Relaxed);
    let result = router.dispatch(ctx.clone(), RecordsConversationPage::NAME, page).await.unwrap();
    let wire = Frame::Message(RpcMessage::Res { id: 1, body: ResBody::Ok(result.clone()) }).encode().unwrap();
    assert!(wire.len() < 4096);
    let page: ConversationPage = serde_json::from_value(result).unwrap();
    assert!(page.messages[0].truncated);
    assert_eq!(page.messages[0].text.len(), PREVIEW_BYTES);
    let result = router.dispatch(ctx, RecordsMessageTextPage::NAME, end).await.unwrap();
    let last: MessageTextPage = serde_json::from_value(result).unwrap();
    assert_eq!(last, MessageTextPage { text: "0000000".into(), next_offset: None });
}

#[test]
fn a_long_answer_is_read_whole_and_a_long_paste_is_not() {
    let d = data();
    let answer = format!("{}끝", "| 표 | 값 |\n".repeat(ANSWER_BYTES / 16));
    assert!(answer.len() > PREVIEW_BYTES * 4 && answer.len() < ANSWER_BYTES);
    let set =
        |id, text: &str| d.store.with(|c| c.execute("UPDATE messages SET text=?1 WHERE id=?2", params![text, id]));
    set(d.ids[0], &answer).unwrap();
    set(d.ids[1], &answer).unwrap();
    set(d.ids[3], &"x".repeat(ANSWER_BYTES + 1)).unwrap();
    let read =
        page(&d.store, &ConversationQuery { session_id: d.session, before: None, until: None }).unwrap().messages;
    assert_eq!((read[0].text.len() <= PREVIEW_BYTES, read[0].truncated), (true, true), "what the person pasted");
    assert_eq!((read[1].text.as_str(), read[1].truncated), (answer.as_str(), false));
    assert_eq!((read[2].text.len(), read[2].truncated), (ANSWER_BYTES, true));
}

#[test]
fn a_page_says_when_its_messages_and_the_next_one_were_written() {
    let d = data();
    let ts = |s: &str| Some(crate::store::ts_from_sql(s));
    let newest = page(&d.store, &ConversationQuery { session_id: d.session, before: None, until: None }).unwrap();
    let written: Vec<_> = newest.messages.iter().map(|m| m.at).collect();
    let [asked, found, fixed] =
        ["2026-11-05T02:01:00.000Z", "2026-11-05T02:04:00.000Z", "2026-11-05T02:05:00.000Z"].map(ts);
    assert_eq!((written, newest.next_at), (vec![asked, found, fixed], None));
    let last = &newest.messages[2];
    let before = |seq, id| ConversationQuery {
        session_id: d.session,
        before: Some(ConversationCursor { seq, id }),
        until: None,
    };
    let older = page(&d.store, &before(last.seq, last.id)).unwrap();
    assert_eq!((older.messages.len(), older.next_at), (2, fixed), "a tool call between them does not count");
    // Past the last message, as a reader that stays on a page asks.
    assert_eq!(page(&d.store, &before(last.seq + 1, Uuid::nil())).unwrap().next_at, None);
}
