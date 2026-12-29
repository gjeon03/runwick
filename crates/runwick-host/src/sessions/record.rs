//! Session records in SQLite (table from migration `0003_sessions`).

use crate::store::{Store, db_err, opt_ts, ts_from_sql, ts_to_sql};
use runwick_core::Ts;
use runwick_core::api::chat::Mode;
use runwick_core::api::sessions::{Session, SessionId, SessionQuery, Tool};
use runwick_core::rpc::{RpcError, codes};
use rusqlite::{OptionalExtension, Row, params};
use uuid::Uuid;

pub fn tool_to_sql(t: Tool) -> &'static str {
    match t {
        Tool::Claude => "claude",
        Tool::Codex => "codex",
        Tool::Shell => "shell",
    }
}

fn tool_from_sql(s: &str) -> Tool {
    match s {
        "claude" => Tool::Claude,
        "codex" => Tool::Codex,
        _ => Tool::Shell,
    }
}

/// A record plus the host-side flag that is not part of the API type.
pub struct Stored {
    pub session: Session,
    /// The run was alive when the host last stopped (or is alive now).
    pub was_running: bool,
    pub has_messages: bool,
}

pub(super) fn from_row(r: &Row) -> rusqlite::Result<Stored> {
    Ok(Stored {
        session: Session {
            id: r.get("id")?,
            project_id: r.get("project_id")?,
            workspace_id: r.get("workspace_id")?,
            // Titles reach tabs, the sidebar and the menu bar: invisible direction and
            // zero-width characters are left out whoever set them (first message, program).
            title: super::live::visible(&r.get::<_, String>("title")?),
            title_user_set: r.get("title_user_set")?,
            tool: tool_from_sql(&r.get::<_, String>("tool")?),
            provider_conv_id: r.get("provider_conv_id")?,
            parent_id: r.get("parent_id")?,
            source_session_id: r.get("source_session_id")?,
            role: r.get("role")?,
            cwd: r.get("cwd")?,
            created_at: ts_from_sql(&r.get::<_, String>("created_at")?),
            last_active_at: opt_ts(r.get("last_active_at")?),
            ended_at: opt_ts(r.get("ended_at")?),
            exit_code: r.get("exit_code")?,
            hidden: r.get("hidden")?,
            archived: r.get("archived")?,
            env_version: r.get::<_, i64>("env_version")? as u64,
            interrupted: false,
            continues: false,
            origin_device: r.get("origin_device").unwrap_or(None),
        },
        was_running: r.get("was_running")?,
        has_messages: r.get("has_messages")?,
    })
}

/// Record a new session in one transaction with what the host says about it: that it is the
/// assistant (`assistant::mark`), or that an assistant started it (`assistant::own`).
pub fn insert(store: &Store, s: &Session, origin: &super::Origin) -> Result<(), RpcError> {
    let taken = store
        .tx(|c| {
            // Two sessions with one conversation would both write its transcript.
            if origin.import.is_some()
                && c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sessions WHERE provider_conv_id = ?1 AND origin_device IS NULL)",
                    [&s.provider_conv_id],
                    |r| r.get(0),
                )?
            {
                return Ok(true);
            }
            c.execute(
                "INSERT INTO sessions (id, project_id, workspace_id, title, title_user_set, tool, provider_conv_id,
                    parent_id, role, cwd, created_at, last_active_at, hidden, archived, env_version, was_running,
                    source_session_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11, 0, 0, ?12, 0, ?13)",
                params![
                    s.id,
                    s.project_id,
                    s.workspace_id,
                    s.title,
                    s.title_user_set,
                    tool_to_sql(s.tool),
                    s.provider_conv_id,
                    s.parent_id,
                    s.role,
                    s.cwd,
                    ts_to_sql(&s.created_at),
                    s.env_version as i64,
                    s.source_session_id,
                ],
            )?;
            if origin.assistant {
                crate::assistant::mark(c, s.id)?;
            }
            if origin.assistant || origin.chat {
                let mode = if origin.chat { Mode::Chat } else { Mode::Terminal };
                crate::chat::save(c, s.id, mode)?;
            }
            origin.owner.map_or(Ok(()), |owner| crate::assistant::own(c, s.id, owner))?;
            Ok(false)
        })
        .map_err(db_err)?;
    if taken { Err(RpcError::new(codes::BUSY, "이미 Runwick에 있는 대화예요")) } else { Ok(()) }
}

/// Take back a session whose first run never started; nothing refers to it yet.
pub fn delete(store: &Store, id: SessionId) -> Result<(), RpcError> {
    store.with(|c| c.execute("DELETE FROM sessions WHERE id = ?1", [id])).map(|_| ()).map_err(db_err)
}

pub fn get(store: &Store, id: SessionId) -> Result<Stored, RpcError> {
    store
        .with(|c| {
            c.query_row(
                "SELECT *, EXISTS(SELECT 1 FROM messages WHERE session_id = sessions.id) AS has_messages
             FROM sessions WHERE id = ?1",
                [id],
                from_row,
            )
            .optional()
        })
        .map_err(db_err)?
        .ok_or_else(|| RpcError::not_found("세션을 찾을 수 없어요"))
}

pub fn list(
    store: &Store,
    q: &SessionQuery,
    candidates: Option<&std::collections::HashSet<SessionId>>,
) -> Result<Vec<Stored>, RpcError> {
    let (sql, ids) = list_sql(q, candidates, None);
    store
        .with(|c| {
            let mut st = c.prepare_cached(&sql)?;
            st.query_map(rusqlite::params_from_iter(ids), from_row)?.collect()
        })
        .map_err(db_err)
}

pub(super) fn list_sql(
    q: &SessionQuery,
    candidates: Option<&std::collections::HashSet<SessionId>>,
    after: Option<SessionId>,
) -> (String, Vec<rusqlite::types::Value>) {
    use rusqlite::types::Value;
    let mut filters = Vec::new();
    let mut ids = Vec::new();
    if let Some(id) = q.project_id {
        filters.push("project_id = ?");
        ids.push(Value::Blob(id.as_bytes().into()));
    }
    if let Some(id) = q.workspace_id {
        filters.push("workspace_id = ?");
        ids.push(Value::Blob(id.as_bytes().into()));
    }
    if !q.include_hidden {
        filters.push("hidden = 0");
    }
    if !q.include_archived {
        filters.push("archived = 0");
    }
    if let Some(candidates) = candidates {
        // Probe the primary key and the small persisted set of interrupted runs.
        // One JSON array keeps the prepared statement reusable at every candidate count.
        filters.push("id IN (SELECT unhex(value) FROM json_each(?) UNION SELECT id FROM sessions WHERE was_running=1)");
        let packed: Vec<_> = candidates.iter().map(|id| id.simple().to_string()).collect();
        ids.push(Value::Text(serde_json::to_string(&packed).expect("UUID strings serialize")));
    }
    if let Some(id) = after {
        // Keep SQLite's original timestamp spelling, including timestamps from older databases.
        filters.push("(created_at, id) > (SELECT created_at, id FROM sessions WHERE id = ?)");
        ids.push(Value::Blob(id.as_bytes().into()));
    }
    let mut sql = String::from(
        "SELECT *, EXISTS(SELECT 1 FROM messages WHERE session_id = sessions.id) AS has_messages FROM sessions",
    );
    if !filters.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&filters.join(" AND "));
    }
    sql.push_str(" ORDER BY created_at, id");
    (sql, ids)
}

/// An uncommitted start is private to this SQLite connection. On exec failure or host crash
/// rollback preserves the previous record, including the provider ID and exit data.
pub fn record_start<T, E>(
    store: &Store,
    id: SessionId,
    now: &Ts,
    env_version: u64,
    conversation: Option<&str>,
    instance: Uuid,
    spawn: impl FnOnce() -> Result<(T, u32), E>,
) -> Result<Result<T, E>, RpcError> {
    enum Attempt<T, E> {
        Spawn(Result<T, E>),
        Conflict(RpcError),
    }
    let mut child = None;
    let result = store.with(|connection| {
        let tx = rusqlite::Transaction::new_unchecked(connection, rusqlite::TransactionBehavior::Immediate)?;
        if let Some(error) = super::survivors::reject_recorded(&tx, id)? {
            return Ok(Attempt::Conflict(error));
        }
        let changed = tx.execute(
            "UPDATE sessions SET was_running = 1, ended_at = NULL, exit_code = NULL, last_active_at = ?2,
             env_version = ?3, provider_conv_id = ?4 WHERE id = ?1 AND archived = 0",
            params![id, ts_to_sql(now), env_version as i64, conversation],
        )?;
        if changed != 1 {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
        match spawn() {
            Ok((pending, pid)) => {
                child = Some(pending);
                super::survivors::record(&tx, id, instance, pid)?;
            }
            Err(error) => return Ok(Attempt::Spawn(Err(error))),
        }
        tx.commit()?;
        Ok(Attempt::Spawn(Ok(child.take().expect("spawn succeeded"))))
    });
    // If COMMIT failed, release the store before the pending child's Drop kills and reaps it.
    drop(child);
    match result.map_err(db_err)? {
        Attempt::Spawn(outcome) => Ok(outcome),
        Attempt::Conflict(error) => Err(error),
    }
}

pub fn mark_ended(
    store: &Store,
    id: SessionId,
    instance: Uuid,
    now: &Ts,
    exit_code: Option<i32>,
) -> Result<(), RpcError> {
    store
        .tx(|c| {
            c.execute(
                "UPDATE sessions SET was_running=0, ended_at=?2, exit_code=?3, last_active_at=?2
                 WHERE id=?1 AND was_running=1 AND NOT EXISTS
                 (SELECT 1 FROM session_processes WHERE session_id=?1 AND instance<>?4)",
                params![id, ts_to_sql(now), exit_code, instance],
            )?;
            c.execute("DELETE FROM session_processes WHERE session_id=?1 AND instance=?2", params![id, instance])
        })
        .map_err(db_err)?;
    Ok(())
}

/// Of `ids`, the CLIs the person started: they count as running when the host stopped.
pub fn mark_stopped_with_host(store: &Store, ids: &[SessionId]) -> Result<(), RpcError> {
    store
        .tx(|c| {
            for id in ids {
                c.execute(
                    "UPDATE sessions SET was_running=1 WHERE id=?1 AND ended_at IS NOT NULL AND archived=0
                     AND parent_id IS NULL AND provider_conv_id IS NOT NULL AND tool<>'shell'",
                    params![id],
                )?;
            }
            Ok(())
        })
        .map_err(db_err)
}

pub fn touch(store: &Store, id: SessionId, at: &Ts) -> Result<(), RpcError> {
    store
        .with(|c| c.execute("UPDATE sessions SET last_active_at = ?2 WHERE id = ?1", params![id, ts_to_sql(at)]))
        .map_err(db_err)?;
    Ok(())
}

#[cfg(test)]
pub fn set_conv_id(store: &Store, id: SessionId, conv: Option<&str>) -> Result<(), RpcError> {
    store
        .with(|c| c.execute("UPDATE sessions SET provider_conv_id = ?2 WHERE id = ?1", params![id, conv]))
        .map_err(db_err)?;
    Ok(())
}

/// Claim a provider conversation id unless another session already holds it.
pub fn claim_conv_id(c: &rusqlite::Connection, id: SessionId, conv: Uuid) -> rusqlite::Result<bool> {
    let changed = c.execute(
        "UPDATE sessions SET provider_conv_id = ?2 WHERE id = ?1 AND provider_conv_id IS NULL
         AND NOT EXISTS (SELECT 1 FROM sessions WHERE provider_conv_id = ?2 AND id <> ?1)",
        params![id, conv.to_string()],
    )?;
    Ok(changed == 1)
}

/// Automatic title from the program (ignored once the person renamed the session).
pub fn set_auto_title(store: &Store, id: SessionId, title: &str) -> Result<bool, RpcError> {
    let n = store
        .with(|c| {
            c.execute(
                "UPDATE sessions SET title = ?2 WHERE id = ?1 AND title_user_set = 0 AND title <> ?2",
                params![id, title],
            )
        })
        .map_err(db_err)?;
    Ok(n == 1)
}

pub fn set_user_title(store: &Store, id: SessionId, title: &str) -> Result<(), RpcError> {
    store
        .with(|c| c.execute("UPDATE sessions SET title = ?2, title_user_set = 1 WHERE id = ?1", params![id, title]))
        .map_err(db_err)?;
    Ok(())
}

pub fn set_flag(store: &Store, id: SessionId, column: Flag, value: bool) -> Result<(), RpcError> {
    let sql = match column {
        Flag::Hidden => "UPDATE sessions SET hidden = ?2 WHERE id = ?1",
        Flag::Archived => "UPDATE sessions SET archived = ?2 WHERE id = ?1",
        Flag::WasRunning => "UPDATE sessions SET was_running = ?2 WHERE id = ?1",
    };
    store.with(|c| c.execute(sql, params![id, value])).map_err(db_err)?;
    Ok(())
}

#[derive(Debug, Clone, Copy)]
pub enum Flag {
    Hidden,
    Archived,
    WasRunning,
}

/// Ids of sessions whose run was alive when the host last stopped.
pub fn interrupted_ids(store: &Store) -> Result<Vec<Uuid>, RpcError> {
    store
        .with(|c| {
            let mut st = c.prepare("SELECT id FROM sessions WHERE was_running = 1")?;
            let rows = st.query_map([], |r| r.get(0))?;
            rows.collect()
        })
        .map_err(db_err)
}
