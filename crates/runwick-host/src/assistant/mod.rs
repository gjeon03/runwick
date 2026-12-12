//! The assistant: a session that lives in a hidden system project. This module owns the
//! assistant folder (guide files the person may edit) and the project record that points at it.

pub mod guidance;

use crate::host::{Ctx, Host};
use crate::projects::{DEFAULT_WORKSPACE_NAME, get_project, get_workspace};
use crate::router::Router;
use crate::store::{Migration, Store, db_err, ts_to_sql};
use crate::{collab, sessions};
use runwick_core::api::assistant::{AssistantGet, AssistantStart, AssistantState, StartAssistant};
use runwick_core::api::projects::{Project, Workspace};
use runwick_core::api::sessions::{Session, SessionInfo, SessionQuery, StartSession};
use runwick_core::paths;
use runwick_core::rpc::{RpcError, topic};
use rusqlite::{OptionalExtension, params};
use std::path::Path;
use std::sync::Arc;
use uuid::Uuid;

pub const MIGRATIONS: &[Migration] = &[
    ("assistant_1_project_kind", "ALTER TABLE projects ADD COLUMN kind TEXT NOT NULL DEFAULT 'normal';"),
    (
        "assistant_2_ownership",
        "CREATE TABLE assistant_owned (session_id BLOB PRIMARY KEY, assistant_id BLOB NOT NULL);",
    ),
];

pub const ASSISTANT_NAME: &str = "Runwick 비서";

/// Written once, on the first run; its presence means the person owns the guide files from then on.
const MARKER: &str = ".runwick-created";

const AGENTS_MD: &str = "# 내 비서 안내\nRunwick 비서에게 늘 지킬 것을 적어 두세요.\n";
const CLAUDE_MD: &str = "@AGENTS.md\n";

/// `runwick ctl` commands the assistant may run without asking the CLI for permission.
const CTL_COMMANDS: [&str; 7] = ["where", "projects", "sessions", "search", "read", "show", "wait"];

pub fn register(r: &mut Router) {
    r.add::<AssistantGet, _, _>(|ctx: Ctx, _: ()| async move { state(&ctx.host) });
    r.add::<AssistantStart, _, _>(|ctx: Ctx, p: StartAssistant| async move { start(&ctx.host, p).await });
}

/// An assistant session lives in an assistant project and has no parent: a worker the
/// assistant delegated into its own folder is an ordinary session.
pub fn is_assistant(store: &Store, session: &Session) -> bool {
    session.parent_id.is_none()
        && store
            .with(|c| {
                c.query_row("SELECT kind FROM projects WHERE id = ?1", [session.project_id], |r| r.get::<_, String>(0))
                    .optional()
            })
            .ok()
            .flatten()
            .is_some_and(|kind| kind == "assistant")
}

/// This computer's assistant project and workspace, if `ensure` has created them. Never creates.
fn own_ids(store: &Store) -> Result<Option<(Uuid, Uuid)>, RpcError> {
    let Ok(root) = paths::assistant_dir().canonicalize() else { return Ok(None) };
    let root = root.to_string_lossy().to_string();
    store
        .with(|c| {
            c.query_row(
                "SELECT p.id, w.id FROM projects p JOIN workspaces w ON w.project_id = p.id
                 WHERE p.root = ?1 AND p.kind = 'assistant' AND w.path = ?1 AND w.kind = 'default'
                   AND w.remote_device_id IS NULL
                 ORDER BY w.archived LIMIT 1",
                [&root],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
        })
        .map_err(db_err)
}

fn state(host: &Arc<Host>) -> Result<AssistantState, RpcError> {
    let own = own_ids(&host.store)?;
    let projects: Vec<Uuid> = host
        .store
        .with(|c| c.prepare("SELECT id FROM projects WHERE kind = 'assistant'")?.query_map([], |r| r.get(0))?.collect())
        .map_err(db_err)?;
    let mut conversations = Vec::new();
    for project_id in projects {
        let q = SessionQuery { project_id: Some(project_id), include_hidden: true, ..Default::default() };
        conversations.extend(
            sessions::session_infos(host, &q)?
                .into_iter()
                .filter(|i| i.session.parent_id.is_none() && i.session.tool.is_agent()),
        );
    }
    conversations.sort_by_key(|i| std::cmp::Reverse((i.session.created_at, i.session.id)));
    Ok(AssistantState { project_id: own.map(|o| o.0), workspace_id: own.map(|o| o.1), conversations })
}

async fn start(host: &Arc<Host>, p: StartAssistant) -> Result<SessionInfo, RpcError> {
    if !p.tool.is_agent() {
        return Err(RpcError::invalid("비서는 Claude Code나 Codex로만 시작할 수 있어요"));
    }
    // Checked before anything starts: a refused takeover must not leave a new session behind.
    if let Some(from) = p.inherit_from {
        let old = sessions::session_record(&host.store, from)
            .map_err(|_| RpcError::invalid("이어받을 대화를 찾을 수 없어요"))?;
        if !is_assistant(&host.store, &old) || old.origin_device.is_some() {
            return Err(RpcError::invalid("이어받을 대화가 이 컴퓨터의 비서 대화가 아니에요"));
        }
    }
    let (_, workspace) = ensure(host)?;
    let info = sessions::start_session(
        host.clone(),
        StartSession {
            workspace_id: workspace.id,
            tool: p.tool,
            title: Some("비서 대화".into()),
            initial_prompt: None,
            parent_id: None,
            role: None,
            cols: p.cols,
            rows: p.rows,
        },
    )
    .await?;
    // A conversation whose CLI did not start gets nothing: the old one keeps its work.
    if info.live.as_ref().is_some_and(|l| l.error.is_some()) {
        return Ok(info);
    }
    if let Some(from) = p.inherit_from {
        collab::exclusive(host, || take_over(&host.store, from, info.session.id)).await.map_err(db_err)?;
        host.bus.changed(&[topic::SESSIONS]);
        collab::changed(host);
    }
    Ok(info)
}

/// A new conversation takes over what an older one still has open: its unfinished delegations,
/// the workers running for it, what it owns, and the person's pause. All in one transaction
/// (run by `start` while no delivery is deciding), so no moved request can start before the pause
/// covers it. The old conversation keeps running, so its own pause stays too.
fn take_over(store: &Store, old: Uuid, new: Uuid) -> rusqlite::Result<()> {
    let open = collab::db::OPEN;
    store.tx(|tx| {
        // Workers first: they are found through the old conversation's open requests.
        tx.execute(
            &format!(
                "UPDATE sessions SET parent_id = ?2
                 WHERE parent_id = ?1
                   AND (ended_at IS NULL
                        OR id IN (SELECT worker_id FROM collab_requests WHERE parent_id = ?1 AND status IN {open}))"
            ),
            params![old, new],
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO collab_holds (parent_id, since)
             SELECT ?2, since FROM collab_holds WHERE parent_id = ?1",
            params![old, new],
        )?;
        // (parent_id, idem_key) is unique: a moved request whose key the new conversation
        // already used loses its key rather than failing the whole move.
        tx.execute(
            &format!(
                "UPDATE collab_requests SET idem_key = NULL
                 WHERE parent_id = ?1 AND status IN {open}
                   AND idem_key IN (SELECT idem_key FROM collab_requests WHERE parent_id = ?2 AND idem_key IS NOT NULL)"
            ),
            params![old, new],
        )?;
        tx.execute(
            &format!("UPDATE collab_requests SET parent_id = ?2 WHERE parent_id = ?1 AND status IN {open}"),
            params![old, new],
        )?;
        tx.execute("UPDATE assistant_owned SET assistant_id = ?2 WHERE assistant_id = ?1", params![old, new])?;
        Ok(())
    })
}

/// Make sure the assistant folder, its guide files and its project exist; return the project
/// and its default workspace. Safe to call repeatedly.
pub fn ensure(host: &Arc<Host>) -> Result<(Project, Workspace), RpcError> {
    ensure_in(host, &paths::assistant_dir())
}

fn ensure_in(host: &Arc<Host>, dir: &Path) -> Result<(Project, Workspace), RpcError> {
    write_folder(dir).map_err(|e| RpcError::internal(format!("비서 폴더를 만들 수 없어요: {e}")))?;
    let root = dir
        .canonicalize()
        .map_err(|e| RpcError::internal(format!("비서 폴더를 열 수 없어요: {e}")))?
        .to_string_lossy()
        .to_string();

    // Never `open_folder`: it would attach this folder to a person's project (a repository
    // above it, a synced project with the same origin) and the rename below would hijack it.
    let now = ts_to_sql(&runwick_core::now());
    let (project_id, workspace_id, changed) = host
        .store
        .tx(|tx| {
            let mut changed = false;
            let found: Option<(Uuid, String, bool)> = tx
                .query_row("SELECT id, kind, archived FROM projects WHERE root = ?1", [&root], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })
                .optional()?;
            let project_id = match found {
                None => {
                    let id = Uuid::now_v7();
                    tx.execute(
                        "INSERT INTO projects (id, name, root, is_git, created_at, last_opened_at, kind, order_index, placement_updated_at)
                         VALUES (?1, ?2, ?3, 0, ?4, ?4, 'assistant',
                            (SELECT COALESCE(MIN(order_index), 0) - 1 FROM projects WHERE group_id IS NULL), ?4)",
                        params![id, ASSISTANT_NAME, root, now],
                    )?;
                    changed = true;
                    id
                }
                Some((id, kind, archived)) => {
                    if kind != "assistant" {
                        tx.execute(
                            "UPDATE projects SET kind = 'assistant', name = ?2 WHERE id = ?1",
                            params![id, ASSISTANT_NAME],
                        )?;
                        changed = true;
                    }
                    if archived {
                        tx.execute("UPDATE projects SET archived = 0 WHERE id = ?1", [id])?;
                        changed = true;
                    }
                    id
                }
            };
            let ws: Option<(Uuid, bool)> = tx
                .query_row(
                    "SELECT id, archived FROM workspaces
                     WHERE project_id = ?1 AND path = ?2 AND kind = 'default' AND remote_device_id IS NULL
                     ORDER BY archived LIMIT 1",
                    params![project_id, root],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let workspace_id = match ws {
                None => {
                    let id = Uuid::now_v7();
                    tx.execute(
                        "INSERT INTO workspaces (id, project_id, name, path, kind, created_at, last_used_at)
                         VALUES (?1, ?2, ?3, ?4, 'default', ?5, ?5)",
                        params![id, project_id, DEFAULT_WORKSPACE_NAME, root, now],
                    )?;
                    changed = true;
                    id
                }
                Some((id, archived)) => {
                    if archived {
                        tx.execute("UPDATE workspaces SET archived = 0 WHERE id = ?1", [id])?;
                        changed = true;
                    }
                    id
                }
            };
            Ok((project_id, workspace_id, changed))
        })
        .map_err(db_err)?;
    if changed {
        host.bus.changed(&[topic::PROJECTS, topic::WORKSPACES]);
    }
    Ok((get_project(&host.store, project_id)?, get_workspace(&host.store, workspace_id)?))
}

/// Create the folder; on the very first run (no marker) also write the guide files that do not
/// exist yet. After that none is written again, whether edited or deleted.
fn write_folder(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let marker = dir.join(MARKER);
    if marker.exists() {
        return Ok(());
    }
    write_if_missing(&dir.join("AGENTS.md"), AGENTS_MD)?;
    write_if_missing(&dir.join("CLAUDE.md"), CLAUDE_MD)?;
    std::fs::create_dir_all(dir.join(".claude"))?;
    write_if_missing(&dir.join(".claude").join("settings.json"), &settings_json())?;
    std::fs::write(marker, "")
}

fn write_if_missing(path: &Path, content: &str) -> std::io::Result<()> {
    if path.exists() {
        return Ok(());
    }
    std::fs::write(path, content)
}

fn settings_json() -> String {
    let allow: Vec<String> = CTL_COMMANDS
        .iter()
        .flat_map(|name| [format!("Bash(runwick ctl {name})"), format!("Bash(runwick ctl {name} *)")])
        .collect();
    let mut s = serde_json::to_string_pretty(&serde_json::json!({ "permissions": { "allow": allow } }))
        .expect("settings serialize");
    s.push('\n');
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;
    use runwick_core::api::host::HostInfo;
    use runwick_core::api::projects::ProjectKind;

    fn test_host() -> Arc<Host> {
        let info = HostInfo {
            host_id: uuid::Uuid::now_v7(),
            device_name: "test".into(),
            version: "test".into(),
            os: "test".into(),
            arch: "test".into(),
            home: String::new(),
            started_at: runwick_core::now(),
            pid: std::process::id(),
            client_id: 0,
            build: String::new(),
        };
        Host::new(info, Store::open_in_memory().unwrap())
    }

    #[test]
    fn assistant_methods_are_for_windows_only() {
        use runwick_core::rpc::Method;
        assert!(crate::router::build().has(AssistantStart::NAME) && crate::router::build().has(AssistantGet::NAME));
        for name in [AssistantStart::NAME, AssistantGet::NAME] {
            assert!(!crate::router::allowed_without_window(name), "{name}");
        }
    }

    #[test]
    fn ensure_creates_the_folder_guides_and_one_project() {
        let host = test_host();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("assistant");
        let (first, ws) = ensure_in(&host, &dir).unwrap();
        let (second, _) = ensure_in(&host, &dir).unwrap();
        assert_eq!(first.id, second.id);
        assert_eq!(second.kind, ProjectKind::Assistant);
        assert_eq!(second.name, ASSISTANT_NAME);
        assert_eq!(second.root, dir.canonicalize().unwrap().to_string_lossy());
        assert_eq!(ws.project_id, first.id);
        assert!(std::fs::read_to_string(dir.join("AGENTS.md")).unwrap().starts_with("# 내 비서 안내\n"));
        assert_eq!(std::fs::read_to_string(dir.join("CLAUDE.md")).unwrap(), "@AGENTS.md\n");
        let settings: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join(".claude/settings.json")).unwrap()).unwrap();
        let allow: Vec<&str> =
            settings["permissions"]["allow"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
        let mut want = Vec::new();
        for n in ["where", "projects", "sessions", "search", "read", "show", "wait"] {
            want.push(format!("Bash(runwick ctl {n})"));
            want.push(format!("Bash(runwick ctl {n} *)"));
        }
        assert_eq!(allow, want.iter().map(String::as_str).collect::<Vec<_>>());
        assert_eq!(settings["permissions"].as_object().unwrap().len(), 1);
        assert!(dir.join(MARKER).exists());
        assert_eq!(crate::projects::list_projects(&host.store).unwrap().len(), 1);
    }

    #[test]
    fn ensure_keeps_the_persons_guides() {
        let host = test_host();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("assistant");
        ensure_in(&host, &dir).unwrap();
        std::fs::write(dir.join("AGENTS.md"), "my rules\n").unwrap();
        ensure_in(&host, &dir).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("AGENTS.md")).unwrap(), "my rules\n");
        std::fs::remove_file(dir.join("AGENTS.md")).unwrap();
        std::fs::remove_file(dir.join("CLAUDE.md")).unwrap();
        ensure_in(&host, &dir).unwrap();
        assert!(!dir.join("AGENTS.md").exists());
        assert!(!dir.join("CLAUDE.md").exists());
    }

    #[test]
    fn an_existing_guide_survives_the_first_run() {
        let host = test_host();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("assistant");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("AGENTS.md"), "already here\n").unwrap();
        ensure_in(&host, &dir).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("AGENTS.md")).unwrap(), "already here\n");
        assert!(dir.join("CLAUDE.md").exists());
        assert!(dir.join(".claude/settings.json").exists());
    }

    #[test]
    fn an_existing_home_folder_keeps_its_kind() {
        let host = test_host();
        let tmp = tempfile::tempdir().unwrap();
        let other = tmp.path().join("other");
        std::fs::create_dir_all(&other).unwrap();
        let opened = crate::projects::open_folder(&host.store, &other.to_string_lossy()).unwrap();
        assert_eq!(opened.project.kind, ProjectKind::Normal);
        let dir = tmp.path().join("assistant");
        let (a, _) = ensure_in(&host, &dir).unwrap();
        ensure_in(&host, &dir).unwrap();
        assert_ne!(a.id, opened.project.id);
        let kept = crate::projects::get_project(&host.store, opened.project.id).unwrap();
        assert_eq!(kept.kind, ProjectKind::Normal);
        assert_eq!(kept.name, opened.project.name);
    }

    #[test]
    fn an_open_repository_above_the_folder_is_left_alone() {
        let host = test_host();
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join(".git")).unwrap();
        let outer = crate::projects::open_folder(&host.store, &tmp.path().to_string_lossy()).unwrap();
        let dir = tmp.path().join("assistant");
        let (a, ws) = ensure_in(&host, &dir).unwrap();
        assert_ne!(a.id, outer.project.id);
        assert_eq!(a.kind, ProjectKind::Assistant);
        assert_eq!(ws.project_id, a.id);
        let after = crate::projects::get_project(&host.store, outer.project.id).unwrap();
        assert_eq!(after.kind, ProjectKind::Normal);
        assert_eq!(after.name, outer.project.name);
        assert_eq!(after.last_opened_at, outer.project.last_opened_at);
        let wss = crate::projects::list_workspaces(
            &host.store,
            &runwick_core::api::projects::WorkspaceQuery { project_id: Some(outer.project.id), include_archived: true },
        )
        .unwrap();
        assert_eq!(wss.len(), 1);
    }

    #[test]
    fn an_archived_assistant_project_comes_back() {
        let host = test_host();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("assistant");
        let (a, ws) = ensure_in(&host, &dir).unwrap();
        host.store
            .with(|c| {
                c.execute("UPDATE projects SET archived = 1", [])?;
                c.execute("UPDATE workspaces SET archived = 1", [])
            })
            .unwrap();
        let (b, ws2) = ensure_in(&host, &dir).unwrap();
        assert_eq!(b.id, a.id);
        assert!(!b.archived);
        assert_eq!(ws2.id, ws.id);
        assert!(!ws2.archived);
        assert_eq!(ws2.project_id, a.id);
    }

    mod take_over_tests {
        use super::*;

        fn seed(store: &Store, ids: &[Uuid]) {
            let (project, workspace) = (Uuid::new_v4(), Uuid::new_v4());
            store
                .with(|c| {
                    c.execute("INSERT INTO projects (id, name, root, created_at) VALUES (?1, 'p', '/tmp', '2026-01-01T00:00:00Z')", [project])?;
                    c.execute("INSERT INTO workspaces (id, project_id, name, path, kind, created_at) VALUES (?1, ?2, 'w', '/tmp', 'default', '2026-01-01T00:00:00Z')", params![workspace, project])?;
                    for id in ids {
                        c.execute("INSERT INTO sessions (id, project_id, workspace_id, title, tool, cwd, created_at) VALUES (?1, ?2, ?3, 's', 'claude', '/tmp', '2026-01-01T00:00:00Z')", params![id, project, workspace])?;
                    }
                    Ok(())
                })
                .unwrap();
        }

        fn request(store: &Store, id: Uuid, parent: Uuid, worker: Uuid, key: Option<&str>, status: &str) {
            store
                .with(|c| {
                    c.execute(
                        "INSERT INTO collab_requests (id, parent_id, worker_id, title, tool, prompt, source, via, idem_key, status, created_at, updated_at)
                         VALUES (?1, ?2, ?3, 't', 'claude', 'p', 'agent', 'typed', ?4, ?5, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
                        params![id, parent, worker, key, status],
                    )
                })
                .unwrap();
        }

        fn key_of(store: &Store, id: Uuid) -> Option<String> {
            store
                .with(|c| c.query_row("SELECT idem_key FROM collab_requests WHERE id = ?1", [id], |r| r.get(0)))
                .unwrap()
        }

        fn parent_of(store: &Store, id: Uuid) -> Uuid {
            store
                .with(|c| c.query_row("SELECT parent_id FROM collab_requests WHERE id = ?1", [id], |r| r.get(0)))
                .unwrap()
        }

        #[test]
        fn the_move_cannot_fail_on_a_repeated_key() {
            let store = Store::open_in_memory().unwrap();
            let (old, new, w1, w2) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
            seed(&store, &[old, new, w1, w2]);
            let (moved, clash, blocker) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
            request(&store, moved, old, w1, Some("same"), "queued");
            request(&store, clash, old, w2, Some("again"), "running");
            // The new conversation already used the key "again" (a CLI that started fast).
            request(&store, blocker, new, w2, Some("again"), "queued");
            take_over(&store, old, new).unwrap();
            assert_eq!(parent_of(&store, moved), new);
            assert_eq!(parent_of(&store, clash), new);
            assert_eq!(parent_of(&store, blocker), new);
            assert_eq!(key_of(&store, moved).as_deref(), Some("same"), "no clash, the key stays");
            assert_eq!(key_of(&store, clash), None, "the clashing key is dropped");
            assert_eq!(key_of(&store, blocker).as_deref(), Some("again"));
        }

        #[test]
        fn a_pause_moves_with_the_work_and_only_a_pause() {
            let store = Store::open_in_memory().unwrap();
            let (old, new, w) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
            seed(&store, &[old, new, w]);
            request(&store, Uuid::new_v4(), old, w, None, "queued");
            take_over(&store, old, new).unwrap();
            let held: Vec<Uuid> = store
                .with(|c| c.prepare("SELECT parent_id FROM collab_holds")?.query_map([], |r| r.get(0))?.collect())
                .unwrap();
            assert!(held.is_empty(), "no pause to carry over");
            store.with(|c| c.execute("INSERT INTO collab_holds (parent_id, since) VALUES (?1, 'x')", [old])).unwrap();
            take_over(&store, old, new).unwrap();
            let held: Vec<Uuid> = store
                .with(|c| c.prepare("SELECT parent_id FROM collab_holds")?.query_map([], |r| r.get(0))?.collect())
                .unwrap();
            let mut want = vec![old, new];
            want.sort();
            let mut held = held;
            held.sort();
            assert_eq!(held, want, "the old conversation keeps running, so its pause stays");
        }
    }
}
