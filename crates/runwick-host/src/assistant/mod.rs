//! The assistant: a session that lives in a hidden system project. This module owns the
//! assistant folder (guide files the person may edit) and the project record that points at it.

use crate::host::Host;
use crate::store::Migration;
use runwick_core::api::projects::{Project, Workspace};
use runwick_core::paths;
use runwick_core::rpc::{RpcError, topic};
use rusqlite::{OptionalExtension, params};
use std::path::Path;
use std::sync::Arc;

pub const MIGRATIONS: &[Migration] =
    &[("assistant_1_project_kind", "ALTER TABLE projects ADD COLUMN kind TEXT NOT NULL DEFAULT 'normal';")];

pub const ASSISTANT_NAME: &str = "Runwick 비서";

/// Written once, on the first run; its presence means the person owns the guide files from then on.
const MARKER: &str = ".runwick-created";

const AGENTS_MD: &str = "# 내 비서 안내\nRunwick 비서에게 늘 지킬 것을 적어 두세요.\n";
const CLAUDE_MD: &str = "@AGENTS.md\n";

/// `runwick ctl` commands the assistant may run without asking the CLI for permission.
const CTL_COMMANDS: [&str; 7] = ["where", "projects", "sessions", "search", "read", "show", "wait"];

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

    let existing: Option<uuid::Uuid> = host
        .store
        .with(|c| {
            c.query_row("SELECT id FROM projects WHERE kind = 'assistant' AND root = ?1", [&root], |r| r.get(0))
                .optional()
        })
        .map_err(crate::store::db_err)?;
    let opened = crate::projects::open_folder(&host.store, &root)?;
    if existing.is_none() {
        host.store
            .with(|c| {
                c.execute(
                    "UPDATE projects SET kind = 'assistant', name = ?2 WHERE id = ?1",
                    params![opened.project.id, ASSISTANT_NAME],
                )
            })
            .map_err(crate::store::db_err)?;
        host.bus.changed(&[topic::PROJECTS, topic::WORKSPACES]);
    }
    Ok((crate::projects::get_project(&host.store, opened.project.id)?, opened.workspace))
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
        let opened = crate::projects::open_folder(&host.store, &tmp.path().to_string_lossy()).unwrap();
        assert_eq!(opened.project.kind, ProjectKind::Normal);
    }
}
