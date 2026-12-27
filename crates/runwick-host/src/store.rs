//! SQLite store. Each feature owns its tables and lists its migrations in `MIGRATIONS`;
//! [`all_migrations`] collects them in a fixed order. A migration runs once, by name.

use anyhow::Context;
use rusqlite::{Connection, OptionalExtension};
use std::path::Path;
use std::sync::Mutex;

pub type Migration = (&'static str, &'static str);

/// Every feature's migrations. Append new features at the end; never reorder or edit a
/// migration that has shipped — add a new one instead.
pub fn all_migrations() -> Vec<Migration> {
    let mut v: Vec<Migration> = Vec::new();
    v.extend_from_slice(crate::meta::MIGRATIONS);
    v.extend_from_slice(crate::projects::MIGRATIONS);
    v.extend_from_slice(crate::sessions::MIGRATIONS);
    v.extend_from_slice(crate::records::MIGRATIONS);
    v.extend_from_slice(crate::timeline::MIGRATIONS);
    v.extend_from_slice(crate::retired::WIKI);
    v.extend_from_slice(crate::retired::JOBS);
    v.extend_from_slice(crate::collab::MIGRATIONS);
    v.extend_from_slice(crate::env::MIGRATIONS);
    v.extend_from_slice(crate::refresh::MIGRATIONS);
    v.extend_from_slice(crate::roles::MIGRATIONS);
    v.extend_from_slice(crate::sync::MIGRATIONS);
    v.extend_from_slice(crate::devices::MIGRATIONS);
    // Like parent_id, the reference may arrive before its source during batched sync.
    v.push((
        "sessions_handoff_1",
        "ALTER TABLE sessions ADD COLUMN source_session_id BLOB;
         CREATE INDEX sessions_source ON sessions(source_session_id);",
    ));
    v.push(("sessions_running_index", "CREATE INDEX sessions_was_running ON sessions(id) WHERE was_running=1"));
    v.extend_from_slice(crate::notes::MIGRATIONS);
    v.extend_from_slice(crate::assistant::MIGRATIONS);
    v.push((
        "sessions_list_paging",
        "CREATE INDEX sessions_created_id ON sessions(created_at, id);
         CREATE INDEX sessions_workspace_created_id ON sessions(workspace_id, created_at, id);
         CREATE INDEX sessions_project_created_id ON sessions(project_id, created_at, id);
         CREATE TABLE session_list_state (revision BLOB NOT NULL);
         INSERT INTO session_list_state VALUES (randomblob(16));
         CREATE TRIGGER sessions_list_insert AFTER INSERT ON sessions BEGIN
             UPDATE session_list_state SET revision = randomblob(16); END;
         CREATE TRIGGER sessions_list_delete AFTER DELETE ON sessions BEGIN
             UPDATE session_list_state SET revision = randomblob(16); END;
         CREATE TRIGGER sessions_list_move AFTER UPDATE OF id, created_at, project_id, workspace_id, hidden, archived
             ON sessions WHEN (OLD.id, OLD.created_at, OLD.project_id, OLD.workspace_id, OLD.hidden, OLD.archived)
                         IS NOT (NEW.id, NEW.created_at, NEW.project_id, NEW.workspace_id, NEW.hidden, NEW.archived) BEGIN
             UPDATE session_list_state SET revision = randomblob(16); END;",
    ));
    v.push((
        "session_process_receipts",
        "CREATE TABLE session_processes (
            session_id BLOB PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
            instance BLOB NOT NULL, scope TEXT NOT NULL, pid INTEGER NOT NULL, birth INTEGER NOT NULL
         );",
    ));
    v.extend_from_slice(crate::import::MIGRATIONS);
    v
}

pub struct Store {
    conn: Mutex<Connection>,
    pub(crate) record_index: Mutex<crate::records::repair::State>,
}

impl Store {
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).ok();
        }
        let conn = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
        if conn.is_readonly(rusqlite::MAIN_DB).unwrap_or(false) {
            anyhow::bail!("데이터 파일에 쓸 수 없어요: {} (권한이나 디스크를 확인해 주세요)", path.display());
        }
        let store = Self::init(conn)?;
        restrict_db_files(path);
        Ok(store)
    }

    pub fn open_in_memory() -> anyhow::Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> anyhow::Result<Self> {
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 1500;
             PRAGMA secure_delete = ON;
             CREATE TABLE IF NOT EXISTS schema_migrations (
                 name TEXT PRIMARY KEY,
                 applied_at TEXT NOT NULL
             );",
        )?;
        let mut store = Self { conn: Mutex::new(conn), record_index: Default::default() };
        store.migrate(&all_migrations())?;
        store.record_index = store.with(crate::records::repair::State::load)?;
        Ok(store)
    }

    pub fn migrate(&self, migrations: &[Migration]) -> anyhow::Result<()> {
        let mut conn = self.conn.lock().unwrap();
        for (name, sql) in migrations {
            let done: Option<String> = conn
                .query_row("SELECT name FROM schema_migrations WHERE name = ?1", [name], |r| r.get(0))
                .optional()?;
            if done.is_some() {
                continue;
            }
            let tx = conn.transaction()?;
            tx.execute_batch(sql).with_context(|| format!("migration {name}"))?;
            tx.execute(
                "INSERT INTO schema_migrations (name, applied_at) VALUES (?1, ?2)",
                rusqlite::params![name, runwick_core::now().to_rfc3339()],
            )?;
            tx.commit()?;
        }
        Ok(())
    }

    /// Run `f` with the connection. Keep work short: the lock is shared by all handlers.
    pub fn with<T>(&self, f: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> rusqlite::Result<T> {
        let conn = self.conn.lock().unwrap();
        f(&conn)
    }

    /// Run `f` on one unchanging view of the data. Only for reading: it never waits for a writer,
    /// such as the index check, which can take long.
    pub fn snapshot<T>(&self, f: impl FnOnce(&rusqlite::Transaction) -> rusqlite::Result<T>) -> rusqlite::Result<T> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let out = f(&tx)?;
        tx.commit()?;
        Ok(out)
    }

    /// Run `f` inside a transaction that writes. It takes the write lock at once: one that reads first and
    /// writes later is refused without waiting when another connection wrote in between.
    pub fn tx<T>(&self, f: impl FnOnce(&rusqlite::Transaction) -> rusqlite::Result<T>) -> rusqlite::Result<T> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let out = f(&tx)?;
        tx.commit()?;
        Ok(out)
    }
}

/// The database and its WAL/SHM files hold conversations and drafts: owner-only.
fn restrict_db_files(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let base = path.as_os_str().to_owned();
    for suffix in ["", "-wal", "-shm"] {
        let mut p = base.clone();
        p.push(suffix);
        let _ = std::fs::set_permissions(Path::new(&p), std::fs::Permissions::from_mode(0o600));
    }
}

/// Timestamps are stored as RFC 3339 text.
pub fn ts_to_sql(ts: &runwick_core::Ts) -> String {
    ts.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub fn ts_from_sql(s: &str) -> runwick_core::Ts {
    chrono::DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&chrono::Utc))
        .unwrap_or_else(|_| chrono::DateTime::<chrono::Utc>::UNIX_EPOCH)
}

pub fn opt_ts(s: Option<String>) -> Option<runwick_core::Ts> {
    s.as_deref().map(ts_from_sql)
}

pub fn db_err(e: rusqlite::Error) -> runwick_core::RpcError {
    use rusqlite::ErrorCode;
    match &e {
        rusqlite::Error::SqliteFailure(f, _)
            if matches!(f.code, ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) =>
        {
            runwick_core::RpcError::new(
                runwick_core::rpc::codes::BUSY,
                "다른 프로그램이 기록 저장소를 쓰고 있어요. 잠시 후 다시 시도해 주세요",
            )
        }
        rusqlite::Error::SqliteFailure(f, _) if f.code == ErrorCode::ReadOnly => {
            runwick_core::RpcError::internal("기록 저장소에 쓸 수 없어요 (권한이나 디스크를 확인해 주세요)")
        }
        rusqlite::Error::SqliteFailure(f, _) if f.code == ErrorCode::DiskFull => {
            runwick_core::RpcError::internal("디스크가 가득 차서 저장하지 못했어요")
        }
        _ => {
            tracing::warn!(error = %e, "unexpected database error");
            runwick_core::RpcError::internal("기록을 저장하지 못했어요. 잠시 후 다시 시도해 주세요")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn unexpected_database_errors_have_a_friendly_message() {
        for error in [
            rusqlite::Error::InvalidQuery,
            rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE),
                Some("UNIQUE constraint failed: projects.root".into()),
            ),
        ] {
            let error = db_err(error);
            assert_eq!(error.code, runwick_core::rpc::codes::INTERNAL);
            assert_eq!(error.message, "기록을 저장하지 못했어요. 잠시 후 다시 시도해 주세요");
        }
    }

    /// The index check writes through its own connection while requests are served.
    #[test]
    fn a_transaction_that_reads_first_is_not_refused_by_another_writer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("runwick.db");
        let store = Store::open(&path).unwrap();
        let other = Connection::open(&path).unwrap();
        other.busy_timeout(std::time::Duration::ZERO).unwrap();
        let note = |c: &Connection, name: &str| {
            c.execute("INSERT INTO schema_migrations (name, applied_at) VALUES (?1, '')", [name])
        };
        store
            .tx(|tx| {
                tx.query_row("SELECT COUNT(*) FROM schema_migrations", [], |r| r.get::<_, i64>(0))?;
                let _ = note(&other, "other");
                note(tx, "ours")
            })
            .unwrap();
        note(&other, "other, afterwards").unwrap();
    }

    #[test]
    fn handoff_migration_preserves_existing_sessions_and_runs_once() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE schema_migrations (name TEXT PRIMARY KEY, applied_at TEXT NOT NULL);").unwrap();
        let store = Store { conn: Mutex::new(c), record_index: Default::default() };
        let migrations = all_migrations();
        let old: Vec<_> = migrations.iter().copied().filter(|m| m.0 != "sessions_handoff_1").collect();
        store.migrate(&old).unwrap();
        let (project, workspace, session) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        store.with(|c| {
            c.execute("INSERT INTO projects (id, name, root, created_at) VALUES (?1, 'old', '/tmp', '2026-01-01T00:00:00Z')", [project])?;
            c.execute("INSERT INTO workspaces (id, project_id, name, path, kind, created_at) VALUES (?1, ?2, 'default', '/tmp', 'default', '2026-01-01T00:00:00Z')", rusqlite::params![workspace, project])?;
            c.execute("INSERT INTO sessions (id, project_id, workspace_id, title, tool, cwd, created_at) VALUES (?1, ?2, ?3, 'old', 'claude', '/tmp', '2026-01-01T00:00:00Z')", rusqlite::params![session, project, workspace])?;
            Ok(())
        }).unwrap();
        store.migrate(&migrations).unwrap();
        store.migrate(&migrations).unwrap();
        let restored = crate::sessions::session_record(&store, session).unwrap();
        assert_eq!(restored.title, "old");
        assert_eq!(restored.source_session_id, None);
        store
            .with(|c| {
                let applied: i64 =
                    c.query_row("SELECT count(*) FROM schema_migrations WHERE name = 'sessions_handoff_1'", [], |r| {
                        r.get(0)
                    })?;
                assert_eq!(applied, 1);
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn notes_migration_preserves_checklists_and_converts_each_nonempty_memo_once() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE schema_migrations (name TEXT PRIMARY KEY, applied_at TEXT NOT NULL);").unwrap();
        let store = Store { conn: Mutex::new(c), record_index: Default::default() };
        let migrations = all_migrations();
        let before_notes = migrations.iter().position(|m| m.0 == "notes_1").unwrap();
        store.migrate(&migrations[..before_notes]).unwrap();
        let at = "2026-01-01T00:00:00.912Z";
        let items = r#"[{"text":"옮길 일","done":true}]"#;
        let nonempty = Uuid::now_v7();
        let empty = Uuid::new_v4();
        store
            .with(|c| {
                for (id, root, memo) in [(nonempty, "/old", "원래 메모"), (empty, "/empty", "")] {
                    c.execute(
                        "INSERT INTO projects (id, name, root, created_at) VALUES (?1, 'old', ?2, ?3)",
                        rusqlite::params![id, root, at],
                    )?;
                    c.execute(
                        "INSERT INTO project_notes (project_id, memo, items, updated_at) VALUES (?1, ?2, ?3, ?4)",
                        rusqlite::params![id, memo, items, at],
                    )?;
                }
                Ok(())
            })
            .unwrap();
        for _ in 0..2 {
            store.migrate(&migrations).unwrap();
        }
        let notes = crate::notes::list(&store, Some(nonempty)).unwrap();
        assert_eq!(notes.len(), 1);
        let note = &notes[0];
        assert_eq!(note.id, crate::notes::legacy_id(nonempty));
        assert_eq!(note.title, "메모");
        assert_eq!(note.body, "원래 메모");
        assert_eq!(note.position, 0);
        assert_eq!(note.updated_at, ts_from_sql(at));
        assert_eq!(note.created_at, ts_from_sql(at));
        assert!(crate::notes::list(&store, Some(empty)).unwrap().is_empty());
        store
            .with(|c| {
                let saved: (String, String, String) = c.query_row(
                    "SELECT memo, items, updated_at FROM project_notes WHERE project_id = ?1",
                    [nonempty],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )?;
                assert_eq!(saved, (String::new(), items.into(), at.into()));
                let global: i64 =
                    c.query_row("SELECT COUNT(*) FROM notes WHERE project_id IS NULL", [], |r| r.get(0))?;
                assert_eq!(global, 0);
                Ok(())
            })
            .unwrap();
    }
}
