//! Accumulate pages on the connection thread. Only a whole list reaches the query cache.
use super::*;
use runwick_core::api::sessions::{SessionListCursor, SessionListPage, SessionListRequest, SessionsListPage};
use std::collections::HashSet;

pub(super) fn start(conn: &HostConn, query: &SessionQuery, current: Arc<AtomicBool>, done: QueryDone) {
    Pages { conn: conn.clone_handles(), query: query.clone(), rows: Vec::new(), seen: HashSet::new(), current, done }
        .fetch(None);
}

struct Pages {
    conn: HostConn,
    query: SessionQuery,
    rows: Vec<SessionInfo>,
    seen: HashSet<Uuid>,
    current: Arc<AtomicBool>,
    done: QueryDone,
}

impl Pages {
    fn fetch(mut self, cursor: Option<SessionListCursor>) {
        let first = cursor.is_none();
        let params = SessionListRequest { query: self.query.clone(), cursor };
        let conn = self.conn.clone_handles();
        conn.request_raw(
            SessionsListPage::NAME,
            serde_json::to_value(&params).unwrap(),
            Box::new(move |res| {
                if !self.current.load(Ordering::Acquire) {
                    return;
                }
                match res.and_then(|v| serde_json::from_value::<SessionListPage>(v).map_err(RpcError::internal)) {
                    Ok(page) => {
                        if let Some(next) = &page.next
                            && (page.rows.last().map(|r| r.session.id) != Some(next.after)
                                || params
                                    .cursor
                                    .as_ref()
                                    .is_some_and(|old| old.after == next.after || old.revision != next.revision))
                        {
                            (self.done)(Err(RpcError::internal("세션 목록의 다음 위치가 올바르지 않아요.")));
                            return;
                        }
                        if page.rows.iter().any(|row| !self.seen.insert(row.session.id)) {
                            (self.done)(Err(RpcError::internal("세션 목록에 같은 세션이 두 번 포함되었어요.")));
                            return;
                        }
                        self.rows.extend(page.rows);
                        if page.next.is_some() {
                            self.fetch(page.next);
                        } else {
                            (self.done)(Ok(Arc::new(self.rows)));
                        }
                    }
                    Err(e) if first && e.code == codes::UNKNOWN_METHOD => {
                        // A pre-paging host supports the original all-in-one response.
                        self.conn.request_raw(
                            SessionsList::NAME,
                            serde_json::to_value(self.query).unwrap(),
                            Box::new(move |res| {
                                (self.done)(res.and_then(|v| {
                                    serde_json::from_value::<Vec<SessionInfo>>(v)
                                        .map(|rows| Arc::new(rows) as AnyArc)
                                        .map_err(RpcError::internal)
                                }));
                            }),
                        );
                    }
                    Err(e) => (self.done)(Err(e)),
                }
            }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::assistant::tests::conversation;
    use runwick_core::api::sessions::Tool;

    struct Requests(std::sync::mpsc::Sender<(u64, String)>);
    impl FrameWriter for Requests {
        fn frame(&mut self, bytes: Vec<u8>, _: Option<Instant>) -> std::io::Result<()> {
            let mut decoder = Decoder::new();
            decoder.push(&bytes);
            let Some(Frame::Message(Message::Req { id, method, .. })) = decoder.next_frame().unwrap() else { panic!() };
            self.0.send((id, method)).unwrap();
            Ok(())
        }
    }

    #[test]
    fn list_refreshes_coalesce_and_old_connections_cannot_publish_late_pages() {
        let key = HostKey::Local;
        let mut hub = Hub::offline(Default::default());
        let conn = HostConn::new(key);
        let (tx, rx) = std::sync::mpsc::channel();
        *conn.writer.lock().unwrap() = Some(Box::new(Requests(tx)));
        *conn.state.lock().unwrap() = ConnState::Connected(HostInfo {
            host_id: Uuid::nil(),
            device_name: "test".into(),
            version: "test".into(),
            os: "test".into(),
            arch: "test".into(),
            home: "/test".into(),
            started_at: runwick_core::now(),
            pid: 1,
            client_id: 1,
            build: String::new(),
        });
        let pending = conn.pending.clone();
        hub.conns.insert(key, conn);
        let response = |expected: &str| {
            let (id, method) = rx.try_recv().unwrap();
            assert_eq!(expected, method);
            pending.lock().unwrap().remove(&id).unwrap()
        };
        let q = SessionQuery::default();
        let row = conversation(Tool::Shell, 0, None);
        assert!(hub.session_list(key, &q).is_first_load());
        let cursor = SessionListCursor { after: row.session.id, revision: Uuid::new_v4() };
        response(SessionsListPage::NAME)(Ok(serde_json::json!({"rows":[row],"next":cursor})));
        hub.pump();
        assert!(hub.session_list(key, &q).data.is_none());
        let second = response(SessionsListPage::NAME);
        for _ in 0..10 {
            hub.invalidate(key, SessionsList::TOPICS);
            assert!(hub.session_list(key, &q).data.is_none());
        }
        assert!(rx.try_recv().is_err());
        second(Ok(serde_json::json!({"rows":[],"next":null})));
        hub.pump();
        let result = hub.session_list(key, &q);
        assert_eq!(result.data.unwrap().as_slice(), std::slice::from_ref(&row));
        assert!(result.loading);
        let late = response(SessionsListPage::NAME);
        assert!(rx.try_recv().is_err(), "ten changes requested just one refresh");
        // Switching connection cancels even a complete response still in the inbox.
        hub.invalidate_host(key);
        hub.session_list(key, &q);
        let fresh = conversation(Tool::Shell, 0, None);
        response(SessionsListPage::NAME)(Ok(serde_json::json!({"rows":[fresh],"next":null})));
        late(Ok(serde_json::json!({"rows":[row],"next":null})));
        hub.pump();
        assert_eq!(hub.session_list(key, &q).data.unwrap().as_slice(), &[fresh]);
        hub.invalidate(key, SessionsList::TOPICS);
        hub.session_list(key, &q);
        response(SessionsListPage::NAME)(Err(RpcError::new(codes::DENIED, "denied")));
        hub.pump();
        assert_eq!(hub.session_list(key, &q).error.unwrap().code, codes::DENIED);
        assert!(rx.try_recv().is_err());
        hub.invalidate(key, SessionsList::TOPICS);
        hub.session_list(key, &q);
        response(SessionsListPage::NAME)(Err(RpcError::new(codes::UNKNOWN_METHOD, "older host")));
        response(SessionsList::NAME)(Ok(serde_json::json!([row])));
        hub.pump();
        assert_eq!(hub.session_list(key, &q).data.unwrap().as_slice(), std::slice::from_ref(&row));

        // A mid-page conflict keeps the complete cached result and retries from the
        // beginning after a short delay. No part of the rejected revision is published.
        hub.invalidate(key, SessionsList::TOPICS);
        hub.session_list(key, &q);
        let new_row = conversation(Tool::Shell, 0, None);
        let cursor = SessionListCursor { after: new_row.session.id, revision: Uuid::new_v4() };
        response(SessionsListPage::NAME)(Ok(serde_json::json!({"rows":[new_row],"next":cursor})));
        response(SessionsListPage::NAME)(Err(RpcError::new(codes::CONFLICT, "changed")));
        hub.pump();
        assert_eq!(hub.session_list(key, &q).data.unwrap().as_slice(), &[row]);
        let entry = hub.entries.values_mut().next().unwrap();
        assert!(entry.stale && entry.retry_at.is_some() && entry.request.is_none());
        entry.retry_at = Some(Instant::now());
        assert!(hub.session_list(key, &q).loading);
        response(SessionsListPage::NAME)(Ok(serde_json::json!({"rows":[new_row],"next":null})));
        hub.pump();
        assert_eq!(hub.session_list(key, &q).data.unwrap().as_slice(), &[new_row]);
    }
}
