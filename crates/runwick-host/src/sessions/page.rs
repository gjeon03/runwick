//! Window browsing in creation order. A changed membership invalidates unfinished lists.
use super::{activity_candidates, info, record};
use crate::host::Host;
use crate::store::db_err;
use runwick_core::api::sessions::{SessionListCursor, SessionListPage, SessionListRequest};
use runwick_core::rpc::{RpcError, codes};
use uuid::Uuid;

const ROWS: usize = 512;
const PAGE_BYTES: usize = 1024 * 1024;
// The response envelope, brackets, commas and fixed-size continuation must also fit.
const SINGLE_ROW_BYTES: usize = runwick_core::wire::MAX_FRAME - 1024;

pub(super) fn fetch(host: &Host, request: &SessionListRequest) -> Result<SessionListPage, RpcError> {
    let candidates = activity_candidates(host, &request.query);
    let (mut sql, params) =
        record::list_sql(&request.query, candidates.as_ref(), request.cursor.as_ref().map(|c| c.after));
    sql.push_str(&format!(" LIMIT {}", ROWS + 1));
    let batch = host
        .store
        .with(|c| {
            let tx = c.unchecked_transaction()?;
            let revision: Uuid = tx.query_row("SELECT revision FROM session_list_state", [], |r| r.get(0))?;
            if request.cursor.as_ref().is_some_and(|cursor| cursor.revision != revision) {
                return Ok(None);
            }
            let mut st = tx.prepare_cached(&sql)?;
            let mut rows = Vec::new();
            let mut bytes = 0;
            let mut more = false;
            for stored in st.query_map(rusqlite::params_from_iter(params), record::from_row)? {
                if rows.len() == ROWS || bytes >= PAGE_BYTES {
                    more = true;
                    break;
                }
                let stored = stored?;
                // Bound records held before the runtime locks are consulted, even for long
                // imported titles, paths or roles. Exact wire accounting follows outside SQLite.
                let s = &stored.session;
                bytes += s.title.len()
                    + s.cwd.len()
                    + s.role.as_ref().map_or(0, String::len)
                    + s.provider_conv_id.as_ref().map_or(0, String::len)
                    + s.origin_device.as_ref().map_or(0, String::len);
                rows.push(stored);
            }
            Ok(Some((revision, rows, more)))
        })
        .map_err(db_err)?;
    let Some((revision, stored, mut more)) = batch else {
        return Err(RpcError::new(codes::CONFLICT, "세션 목록이 바뀌어 처음부터 다시 읽어요."));
    };
    let mut rows = Vec::with_capacity(stored.len());
    let mut bytes = 0;
    for record in stored {
        let row = info(host, record);
        let size = serde_json::to_vec(&row).map_err(RpcError::internal)?.len() + 1;
        if !rows.is_empty() && bytes + size > PAGE_BYTES {
            more = true;
            break;
        }
        if size > SINGLE_ROW_BYTES {
            return Err(RpcError::invalid("세션 하나의 정보가 전송할 수 있는 크기를 넘었어요."));
        }
        bytes += size;
        rows.push(row);
    }
    let next = if more { rows.last().map(|row| SessionListCursor { after: row.session.id, revision }) } else { None };
    Ok(SessionListPage { rows, next })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::archive_tests::fixture;
    use runwick_core::api::sessions::SessionQuery;

    #[test]
    fn index_seeks_for_later_pages_and_membership_changes_invalidate_the_cursor() {
        let (ctx, _, id, _) = fixture();
        let host = &ctx.host;
        let s = record::get(&host.store, id).unwrap().session;
        let q = SessionQuery { include_hidden: true, workspace_id: Some(s.workspace_id), ..Default::default() };
        let other = Uuid::new_v4();
        host.store
            .with(|c| {
                c.execute(
                    "INSERT INTO sessions(id,project_id,workspace_id,title,tool,cwd,created_at)
                SELECT ?2,project_id,workspace_id,title,tool,cwd,created_at FROM sessions WHERE id=?1",
                    [id, other],
                )?;
                c.execute("UPDATE sessions SET role=replace(hex(zeroblob(600000)),'0','界')", [])?;
                for (scope, index) in [
                    (q.clone(), "sessions_workspace_created_id"),
                    (
                        SessionQuery { project_id: Some(s.project_id), ..Default::default() },
                        "sessions_project_created_id",
                    ),
                    (SessionQuery::default(), "sessions_created_id"),
                ] {
                    let (sql, args) = record::list_sql(&scope, None, Some(id));
                    let mut plan = c.prepare(&format!("EXPLAIN QUERY PLAN {sql} LIMIT 513"))?;
                    let steps = plan
                        .query_map(rusqlite::params_from_iter(args), |r| r.get::<_, String>(3))?
                        .collect::<Result<Vec<_>, _>>()?;
                    assert!(
                        steps.iter().any(|step| step.contains("SEARCH sessions USING INDEX")
                            && step.contains(index)
                            && step.contains("created_at")),
                        "{steps:?}"
                    );
                    assert!(!steps.iter().any(|step| step.contains("TEMP B-TREE")), "{steps:?}");
                }
                Ok(())
            })
            .unwrap();
        let request = SessionListRequest { query: q, cursor: None };
        let page = fetch(host, &request).unwrap();
        assert_eq!(page.rows.len(), 1);
        let wire = serde_json::to_vec(&page).unwrap().len();
        assert!(wire > PAGE_BYTES && wire < runwick_core::wire::MAX_FRAME);
        let next = SessionListRequest { cursor: page.next, ..request };
        let last = fetch(host, &next).unwrap();
        assert_eq!(last.rows.len(), 1);
        assert!(last.next.is_none());
        assert!(page.rows[0].session.id < last.rows[0].session.id);
        host.store.with(|c| c.execute("UPDATE sessions SET archived=1 WHERE id=?1", [id])).unwrap();
        assert_eq!(fetch(host, &next).unwrap_err().code, codes::CONFLICT);
    }
}
