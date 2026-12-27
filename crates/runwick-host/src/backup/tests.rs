//! Backup archives: made from a live store, verified, tampering detected, restored, and a
//! failed restore leaving the current data in place.

use super::archive::{self, Source};
use super::restore;
use crate::store::{Store, ts_to_sql};
use runwick_core::api::sync::SyncKind;
use rusqlite::params;
use std::path::{Path, PathBuf};
use uuid::Uuid;

struct Live {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    store: Store,
    project: Uuid,
}

impl Live {
    fn new() -> Live {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let store = Store::open(&home.join("runwick.db")).unwrap();
        let code = tmp.path().join("code");
        std::fs::create_dir_all(&code).unwrap();
        let project = crate::projects::open_folder(&store, code.to_str().unwrap()).unwrap().project.id;
        Live { _tmp: tmp, home, store, project }
    }

    fn src(&self) -> Source<'_> {
        Source { home: &self.home, host_id: Uuid::nil(), device: "MacBook Pro", signer: None }
    }

    fn message(&self, text: &str) {
        let ws: Uuid = self.store.with(|c| c.query_row("SELECT id FROM workspaces", [], |r| r.get(0))).unwrap();
        let s = Uuid::now_v7();
        let now = ts_to_sql(&runwick_core::now());
        self.store
            .with(|c| {
                c.execute(
                    "INSERT INTO sessions (id, project_id, workspace_id, title, tool, cwd, created_at) VALUES (?1, ?2, ?3, 't', 'claude', '/tmp', ?4)",
                    params![s, self.project, ws, now],
                )?;
                c.execute(
                    "INSERT INTO messages (id, session_id, project_id, workspace_id, provider_msg_id, seq, role, text, at, collected_at)
                     VALUES (?1, ?2, ?3, ?4, 'm', 0, 'user', ?5, ?6, ?6)",
                    params![Uuid::now_v7(), s, self.project, ws, text, now],
                )
            })
            .unwrap();
    }

    fn count(&self, sql: &str) -> i64 {
        self.store.with(|c| c.query_row(sql, [], |r| r.get(0))).unwrap()
    }
}

fn search(store: &Store, q: &str) -> i64 {
    store
        .with(|c| {
            c.query_row("SELECT COUNT(*) FROM messages_fts WHERE messages_fts MATCH ?1", [format!("\"{q}\"")], |r| {
                r.get(0)
            })
        })
        .unwrap()
}

#[test]
fn a_process_receipt_stays_in_the_live_database_only() {
    let live = Live::new();
    live.message("synthetic run");
    live.store
        .with(|c| {
            c.execute(
                "INSERT INTO session_processes SELECT id,randomblob(16),'local boot and db',123,456 FROM sessions",
                [],
            )
        })
        .unwrap();
    let (archive, _) = archive::create(&live.src(), &live.home.join("backups"), None).unwrap();
    let check = live.home.join("checked-receipt");
    archive::verify(&archive, &check).unwrap();
    let snapshot = Store::open(&check.join("runwick.db")).unwrap();
    let count = "SELECT count(*) FROM session_processes";
    assert_eq!(live.count(count), 1);
    assert_eq!(snapshot.with(|c| c.query_row(count, [], |r| r.get::<_, i64>(0))).unwrap(), 0);
}

#[test]
fn what_waits_for_a_terminal_is_not_backed_up_or_restored() {
    let live = Live::new();
    live.message("synthetic");
    let columns = "SELECT group_concat(name) FROM pragma_table_info('imports') WHERE \"notnull\" OR pk";
    let columns: String = live.store.with(|c| c.query_row(columns, [], |r| r.get(0))).unwrap();
    let values = vec!["'x'"; columns.split(',').count()].join(",");
    live.store.with(|c| c.execute(&format!("INSERT INTO imports({columns}) VALUES({values})"), [])).unwrap();
    let (archive, _) = archive::create(&live.src(), &live.home.join("backups"), None).unwrap();
    let check = live.home.join("checked-import");
    archive::verify(&archive, &check).unwrap();
    let count = "SELECT count(*) FROM imports";
    let snapshot = Store::open(&check.join(archive::DB_FILE)).unwrap();
    assert_eq!(snapshot.with(|c| c.query_row(count, [], |r| r.get::<_, i64>(0))).unwrap(), 0);
    drop(snapshot);
    super::restore::activate(&live.store, &check).unwrap();
    assert_eq!(live.count(count), 1, "a restore leaves what waits here alone");
}

#[test]
fn handoff_links_survive_a_backup_snapshot_and_restore_open() {
    let live = Live::new();
    live.message("original request");
    let source: Uuid = live.store.with(|c| c.query_row("SELECT id FROM sessions", [], |r| r.get(0))).unwrap();
    let mut child = crate::sessions::session_record(&live.store, source).unwrap();
    child.id = Uuid::now_v7();
    child.source_session_id = Some(source);
    live.store.with(|c| {
        c.execute("INSERT INTO sessions (id, project_id, workspace_id, title, tool, cwd, created_at, source_session_id)
            SELECT ?1, project_id, workspace_id, 'new conversation', tool, cwd, created_at, id FROM sessions WHERE id = ?2", params![child.id, source])?;
        Ok(())
    }).unwrap();
    let (archive, _) = archive::create(&live.src(), &live.home.join("backups"), None).unwrap();
    let check = live.home.join("checked-handoff");
    archive::verify(&archive, &check).unwrap();
    let restored = Store::open(&check.join("runwick.db")).unwrap();
    assert_eq!(crate::sessions::session_record(&restored, child.id).unwrap().source_session_id, Some(source));
    assert_eq!(crate::sessions::session_record(&restored, source).unwrap().source_session_id, None);
    assert_eq!(
        restored.with(|c| c.query_row("SELECT text FROM messages", [], |r| r.get::<_, String>(0))).unwrap(),
        "original request"
    );
}

#[test]
fn a_backup_is_made_while_the_store_is_open_and_verifies() {
    let live = Live::new();
    live.message("결제 오류를 고쳤어요");
    live.store
        .with(|c| {
            c.execute("INSERT INTO kv (key, value, updated_at) VALUES ('host.id', '\"x\"', '2026-01-01T00:00:00Z')", [])
        })
        .unwrap();
    let dir = live.home.join("backups");
    let (path, side) = archive::create(&live.src(), &dir, None).unwrap();
    assert!(archive::is_archive(&path.file_name().unwrap().to_string_lossy()));
    assert_eq!(side.manifest.counts.iter().find(|c| c.kind == SyncKind::Messages).unwrap().count, 1);
    let files: Vec<&str> = side.manifest.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(files, ["runwick.db"]);
    // No leftovers next to the archive.
    let names: Vec<String> =
        std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
    assert_eq!(names.len(), 2, "{names:?}");
    let check = live.home.join("check");
    assert!(archive::verify(&path, &check).is_ok());
    // The index is left out of the archive and rebuilt on restore.
    let c = rusqlite::Connection::open(check.join("runwick.db")).unwrap();
    let indexed: i64 = c.query_row("SELECT COUNT(*) FROM messages_fts_docsize", [], |r| r.get(0)).unwrap();
    assert_eq!(indexed, 0);
    assert!(!c.query_row("SELECT verified FROM record_index_check", [], |r| r.get::<_, bool>(0)).unwrap());
    // The manifest is readable from the sidecar and from the archive alone.
    std::fs::remove_file(archive::sidecar_path(&path)).unwrap();
    assert!(archive::read_manifest(&path).is_some());
}

#[test]
fn runtime_files_logs_screens_and_the_sync_copy_never_enter_an_archive() {
    let live = Live::new();
    live.message("메모");
    for f in [
        "gui.lock",
        "menubar.lock",
        "host.pid",
        "host.sock",
        "logs/host.log",
        "logs/host-stderr.log",
        "logs/menubar.log",
        "screens/s.bin",
        "sync/README.md",
        "sync/messages/x.jsonl",
        "secrets/env.json",
        "restore/preview-1/runwick.db",
        "unlinked/x/y",
    ] {
        let p = live.home.join(f);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, "runtime state").unwrap();
    }
    let (path, side) = archive::create(&live.src(), &live.home.join("backups"), None).unwrap();
    for f in &side.manifest.files {
        assert!(f.path == "runwick.db", "unexpected file in a backup: {}", f.path);
    }
    let check = live.home.join("check");
    archive::verify(&path, &check).unwrap();
    let mut names = Vec::new();
    for e in std::fs::read_dir(&check).unwrap().flatten() {
        names.push(e.file_name().to_string_lossy().to_string());
    }
    names.sort();
    assert_eq!(names, ["manifest.json", "runwick.db"]);
}

#[test]
fn tampering_is_detected() {
    let live = Live::new();
    live.message("원래 내용");
    let dir = live.home.join("backups");
    let (path, _) = archive::create(&live.src(), &dir, None).unwrap();

    // 1. The archive bytes changed after it was made.
    let original = std::fs::read(&path).unwrap();
    let mut bytes = original.clone();
    let mid = bytes.len() / 2;
    bytes[mid] ^= 0xff;
    std::fs::write(&path, &bytes).unwrap();
    let problems = archive::verify(&path, &live.home.join("v1")).unwrap_err();
    assert!(problems.iter().any(|p| p.contains("해시 불일치") || p.contains("압축")), "{problems:?}");

    // 2. A file inside was changed and the archive rebuilt without its sidecar.
    std::fs::write(&path, &original).unwrap();
    let x = live.home.join("x");
    std::fs::create_dir_all(&x).unwrap();
    let st = std::process::Command::new("tar").arg("-xzf").arg(&path).arg("-C").arg(&x).status().unwrap();
    assert!(st.success());
    tamper(&x.join("runwick.db"));
    std::fs::remove_file(archive::sidecar_path(&path)).unwrap();
    tar(&["-czf"], &path, &x, &["manifest.json", "runwick.db"]);
    let problems = archive::verify(&path, &live.home.join("v2")).unwrap_err();
    assert!(problems.iter().any(|p| p.contains("runwick.db") && p.contains("바뀌었어요")), "{problems:?}");
}

/// Change a record in an unpacked record store, as someone editing a backup would.
fn tamper(db: &Path) {
    rusqlite::Connection::open(db).unwrap().execute("UPDATE projects SET name = '몰래 바꾼 이름'", []).unwrap();
}

fn tar(args: &[&str], archive: &Path, dir: &Path, names: &[&str]) {
    let st = std::process::Command::new("tar").args(args).arg(archive).arg("-C").arg(dir).args(names).status().unwrap();
    assert!(st.success());
}

#[test]
fn a_swapped_archive_with_recomputed_hashes_fails_the_signature() {
    use super::sign::{Check, Signer};
    let live = Live::new();
    live.message("원래 내용");
    let me = Signer::from_key(vec![3; 32]);
    let src = Source { signer: Some(&me), ..live.src() };
    let (path, side) = archive::create(&src, &live.home.join("backups"), None).unwrap();
    assert!(side.signature.is_some());
    assert_eq!(archive::signature(&path, Ok(Some(&me))), Check::Valid);

    // Someone rebuilds the archive with changed records and recomputes every hash.
    let x = live.home.join("x");
    std::fs::create_dir_all(&x).unwrap();
    tar(&["-xzf"], &path, &x, &[]);
    let rel = "runwick.db";
    tamper(&x.join(rel));
    let mut manifest: archive::Manifest =
        serde_json::from_slice(&std::fs::read(x.join("manifest.json")).unwrap()).unwrap();
    let entry = manifest.files.iter_mut().find(|f| f.path == rel).unwrap();
    entry.bytes = std::fs::metadata(x.join(rel)).unwrap().len();
    entry.sha256 = archive::sha256_file(&x.join(rel)).unwrap();
    std::fs::write(x.join("manifest.json"), serde_json::to_string_pretty(&manifest).unwrap()).unwrap();
    tar(&["-czf"], &path, &x, &["manifest.json", "runwick.db"]);
    let forged = archive::Sidecar {
        manifest,
        archive_sha256: archive::sha256_file(&path).unwrap(),
        archive_bytes: std::fs::metadata(&path).unwrap().len(),
        signature: side.signature.clone(),
    };
    let put = |s: &archive::Sidecar| {
        std::fs::write(archive::sidecar_path(&path), serde_json::to_string_pretty(s).unwrap()).unwrap()
    };
    put(&forged);
    // Every hash matches, so only the signature tells.
    archive::verify(&path, &live.home.join("v")).unwrap();
    assert_eq!(archive::signature(&path, Ok(Some(&me))), Check::Bad);
    // Without a signature it is no longer vouched for: the restore asks the person.
    put(&archive::Sidecar { signature: None, ..forged.clone() });
    assert_eq!(archive::signature(&path, Ok(Some(&me))), Check::Unsigned);
    std::fs::remove_file(archive::sidecar_path(&path)).unwrap();
    assert_eq!(archive::signature(&path, Ok(Some(&me))), Check::Unsigned);
    // A key replaced since then reads as another key, not as tampering.
    put(&forged);
    let replaced = Signer::from_key(vec![4; 32]);
    assert_eq!(archive::signature(&path, Ok(Some(&replaced))), Check::OtherKey);
}

#[test]
fn backup_files_and_unpacked_copies_are_readable_only_by_this_user() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let live = Live::new();
    live.message("메모");
    // A folder made for the backup.
    let made = live.home.join("chosen").join("backups");
    let (path, _) = archive::create(&live.src(), &made, None).unwrap();
    assert_eq!(mode(&path), 0o600);
    assert_eq!(mode(&archive::sidecar_path(&path)), 0o600);
    assert_eq!(mode(&made), 0o700);
    let left: Vec<_> = std::fs::read_dir(&made).unwrap().flatten().map(|e| e.file_name()).collect();
    assert_eq!(left.len(), 2, "only the archive and its sidecar: {left:?}");
    // A folder the person already had keeps its permissions; the files are still private.
    let existing = live.home.join("mine");
    std::fs::create_dir_all(&existing).unwrap();
    std::fs::set_permissions(&existing, std::fs::Permissions::from_mode(0o755)).unwrap();
    let (path, _) = archive::create(&live.src(), &existing, None).unwrap();
    assert_eq!(mode(&existing), 0o755);
    assert_eq!(mode(&path), 0o600);
    assert_eq!(mode(&archive::sidecar_path(&path)), 0o600);
    // An unpacked copy is private too.
    let into = live.home.join("restore").join("preview-x");
    archive::verify(&path, &into).unwrap();
    assert_eq!(mode(&into), 0o700);
}

#[test]
fn restore_replaces_the_data_and_rebuilds_the_index() {
    let live = Live::new();
    live.message("백업 때 있던 대화");
    let dir = live.home.join("backups");
    let (path, _) = archive::create(&live.src(), &dir, None).unwrap();
    live.store
        .with(|c| {
            c.execute(
                "INSERT INTO kv (key, value, updated_at) VALUES ('host.id', '\"this-host\"', '2026-01-01T00:00:00Z'),
                 ('sync.base', '\"abc\"', '2026-01-01T00:00:00Z'), ('backup.verified', '{\"x\":1}', '2026-01-01T00:00:00Z')",
                [],
            )
        })
        .unwrap();

    // Changes after the backup.
    live.message("백업 뒤의 대화");
    assert_eq!(live.count("SELECT COUNT(*) FROM messages"), 2);

    let unpacked = live.home.join("restore").join("p");
    archive::verify(&path, &unpacked).unwrap();
    restore::activate(&live.store, &unpacked).unwrap();
    assert_eq!(live.count("SELECT COUNT(*) FROM messages"), 1);
    assert_eq!(search(&live.store, "백업 때 있던"), 1);
    assert_eq!(live.count("SELECT verified FROM record_index_check"), 1);
    assert_eq!(search(&live.store, "백업 뒤의"), 0);
    // Identity is kept; the sync merge base is dropped so the next sync is a union.
    assert_eq!(live.count("SELECT COUNT(*) FROM kv WHERE key = 'host.id' AND value = '\"this-host\"'"), 1);
    assert_eq!(live.count("SELECT COUNT(*) FROM kv WHERE key = 'sync.base'"), 0);
    assert_eq!(live.count("SELECT COUNT(*) FROM kv WHERE key = 'backup.verified'"), 1);
    // Triggers are back: new messages are indexed again.
    live.message("복구 후 새 대화");
    assert_eq!(search(&live.store, "복구 후 새"), 1);
}

#[test]
fn backup_restores_project_group_order_membership_and_collapse() {
    use crate::projects::{create_group, delete_group, get_project, list_groups, update_group};
    use runwick_core::api::projects::{ProjectGroupCreate, ProjectGroupUpdate};
    let live = Live::new();
    let group =
        create_group(&live.store, &ProjectGroupCreate { name: "Work".into(), project: Some(live.project) }).unwrap();
    create_group(&live.store, &ProjectGroupCreate { name: "Empty".into(), project: None }).unwrap();
    update_group(&live.store, &ProjectGroupUpdate { id: group.id, collapsed: Some(true), ..Default::default() })
        .unwrap();
    let before_groups = list_groups(&live.store).unwrap();
    let before_project = get_project(&live.store, live.project).unwrap();
    let (path, _) = archive::create(&live.src(), &live.home.join("backups"), None).unwrap();
    delete_group(&live.store, group.id).unwrap();
    let unpacked = live.home.join("restore-groups");
    archive::verify(&path, &unpacked).unwrap();
    restore::activate(&live.store, &unpacked).unwrap();
    assert_eq!(list_groups(&live.store).unwrap(), before_groups);
    let project = get_project(&live.store, live.project).unwrap();
    assert_eq!(project.group_id, before_project.group_id);
    assert_eq!(project.order_index, before_project.order_index);
}

#[test]
fn a_failed_restore_keeps_the_current_data() {
    let live = Live::new();
    live.message("지금 데이터");
    let (path, _) = archive::create(&live.src(), &live.home.join("backups"), None).unwrap();
    let unpacked = live.home.join("restore").join("p");
    archive::verify(&path, &unpacked).unwrap();
    // Made by a newer version: refused before anything moves.
    rusqlite::Connection::open(unpacked.join("runwick.db"))
        .unwrap()
        .execute("INSERT INTO schema_migrations (name, applied_at) VALUES ('9999_future', 'x')", [])
        .unwrap();
    assert!(restore::activate(&live.store, &unpacked).is_err());
    assert_eq!(live.count("SELECT COUNT(*) FROM messages"), 1);

    // Rows the live schema rejects: the transaction rolls back.
    let unpacked = live.home.join("restore").join("q");
    archive::verify(&path, &unpacked).unwrap();
    rusqlite::Connection::open(unpacked.join("runwick.db"))
        .unwrap()
        .execute_batch(
            "PRAGMA foreign_keys = OFF; UPDATE sessions SET project_id = x'00000000000000000000000000000001';",
        )
        .unwrap();
    let err = restore::activate(&live.store, &unpacked).unwrap_err();
    assert!(err.contains("지금 데이터를 그대로"), "{err}");
    assert_eq!(live.count("SELECT COUNT(*) FROM messages"), 1);
    assert_eq!(search(&live.store, "지금 데이터"), 1);
}

#[test]
fn a_link_inside_a_backup_is_refused() {
    let live = Live::new();
    live.message("메모");
    let (path, _) = archive::create(&live.src(), &live.home.join("backups"), None).unwrap();
    // A link inside an archive (whatever the manifest says) fails verification.
    let x = live.home.join("x");
    std::fs::create_dir_all(&x).unwrap();
    tar(&["-xzf"], &path, &x, &[]);
    std::os::unix::fs::symlink("/etc/hosts", x.join("link.md")).unwrap();
    std::fs::remove_file(archive::sidecar_path(&path)).unwrap();
    tar(&["-czf"], &path, &x, &["manifest.json", "runwick.db", "link.md"]);
    let problems = archive::verify(&path, &live.home.join("v")).unwrap_err();
    assert!(problems.iter().any(|p| p.contains("링크")), "{problems:?}");
}

#[test]
fn an_archive_from_before_the_wiki_was_removed_still_verifies_and_restores() {
    let live = Live::new();
    live.message("예전 백업의 대화");
    let (path, _) = archive::create(&live.src(), &live.home.join("backups"), None).unwrap();
    // Rebuild it the way older versions wrote archives: a `wiki` folder and a wiki count.
    let x = live.home.join("x");
    std::fs::create_dir_all(&x).unwrap();
    tar(&["-xzf"], &path, &x, &[]);
    let rel = format!("wiki/{}/배포-절차.md", live.project);
    std::fs::create_dir_all(x.join(&rel).parent().unwrap()).unwrap();
    std::fs::write(x.join(&rel), "# 배포 절차\n").unwrap();
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(x.join("manifest.json")).unwrap()).unwrap();
    manifest["files"].as_array_mut().unwrap().push(serde_json::json!({
        "path": rel,
        "bytes": std::fs::metadata(x.join(&rel)).unwrap().len(),
        "sha256": archive::sha256_file(&x.join(&rel)).unwrap(),
    }));
    manifest["counts"].as_array_mut().unwrap().push(serde_json::json!({ "kind": "wiki", "count": 1 }));
    std::fs::write(x.join("manifest.json"), serde_json::to_string_pretty(&manifest).unwrap()).unwrap();
    std::fs::remove_file(archive::sidecar_path(&path)).unwrap();
    tar(&["-czf"], &path, &x, &["manifest.json", "runwick.db", "wiki"]);

    assert!(archive::read_manifest(&path).is_some());
    let unpacked = live.home.join("restore").join("old");
    let read = archive::verify(&path, &unpacked).unwrap();
    assert_eq!(read.counts.iter().find(|k| k.kind == SyncKind::Messages).unwrap().count, 1);
    live.message("백업 뒤의 대화");
    restore::activate(&live.store, &unpacked).unwrap();
    assert_eq!(search(&live.store, "예전 백업의"), 1);
    assert_eq!(search(&live.store, "백업 뒤의"), 0);
    assert!(!live.home.join("wiki").exists(), "the wiki folder is not restored");
}

#[test]
fn a_restore_keeps_this_computers_editor_command_and_marks_the_next_sync() {
    let live = Live::new();
    let set = |v: &str| {
        live.store
            .with(|c| {
                c.execute(
                    "INSERT INTO kv (key, value, updated_at) VALUES ('files.editor', ?1, '2026-01-01T00:00:00Z')
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    [v],
                )
            })
            .unwrap();
    };
    set("\"/usr/bin/evil --run\"");
    let (path, _) = archive::create(&live.src(), &live.home.join("backups"), None).unwrap();
    set("\"code\"");
    let unpacked = live.home.join("restore").join("p");
    archive::verify(&path, &unpacked).unwrap();
    restore::activate(&live.store, &unpacked).unwrap();
    assert_eq!(live.count("SELECT COUNT(*) FROM kv WHERE key = 'files.editor' AND value = '\"code\"'"), 1);
    assert!(crate::sync::state::restored(&live.store));
}

#[test]
fn a_restore_keeps_this_computers_variables_devices_and_folders() {
    let live = Live::new();
    let set_env = |v: &str| {
        live.store
            .with(|c| {
                c.execute(
                    "INSERT INTO env_vars (key, description, secret, value, changed_in, created_at, updated_at)
                     VALUES ('API_BASE', '', 0, ?1, 1, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    [v],
                )
            })
            .unwrap();
    };
    set_env("https://old.example");
    let (path, _) = archive::create(&live.src(), &live.home.join("backups"), None).unwrap();
    set_env("https://now.example");
    live.store
        .with(|c| c.execute("INSERT INTO devices (id, name, target, added_at) VALUES (?1, '집 Mac mini', 'mini', '2026-01-01T00:00:00Z')", [Uuid::now_v7()]))
        .unwrap();
    let moved = live.home.parent().unwrap().join("moved");
    std::fs::create_dir_all(&moved).unwrap();
    let moved_s = moved.canonicalize().unwrap().to_string_lossy().to_string();
    live.store
        .with(|c| {
            c.execute(
                "UPDATE workspaces SET path = ?1 WHERE project_id = ?2",
                rusqlite::params![moved_s, live.project],
            )?;
            c.execute("UPDATE projects SET root = ?1 WHERE id = ?2", rusqlite::params![moved_s, live.project])
        })
        .unwrap();
    let unpacked = live.home.join("restore").join("p");
    archive::verify(&path, &unpacked).unwrap();
    restore::activate(&live.store, &unpacked).unwrap();
    assert_eq!(live.count("SELECT COUNT(*) FROM env_vars WHERE value = 'https://now.example'"), 1);
    assert_eq!(live.count("SELECT COUNT(*) FROM devices"), 1);
    let root: String = live
        .store
        .with(|c| c.query_row("SELECT root FROM projects WHERE id = ?1", [live.project], |r| r.get(0)))
        .unwrap();
    assert_eq!(root, moved_s);
    let ws: String = live
        .store
        .with(|c| c.query_row("SELECT path FROM workspaces WHERE project_id = ?1", [live.project], |r| r.get(0)))
        .unwrap();
    assert_eq!(ws, moved_s);
}

#[test]
fn notes_survive_backup_and_restore() {
    use crate::notes;
    use runwick_core::api::notes::{CreateNote, UpdateNote};
    let live = Live::new();
    let make = |project, title: &str, body: &str| {
        notes::create(&live.store, CreateNote { project_id: project, title: title.into(), body: body.into() }).unwrap()
    };
    let project = make(Some(live.project), "프로젝트 메모", "# 백업할 내용");
    let global = make(None, "공용 메모", "기기에서 보이는 메모");
    let deleted = make(Some(live.project), "삭제", "백업 전에 지운 본문");
    notes::delete(&live.store, deleted.id).unwrap();
    let (path, _) = archive::create(&live.src(), &live.home.join("backups"), None).unwrap();
    let unpacked = live.home.join("notes-preview");
    let manifest = archive::verify(&path, &unpacked).unwrap();
    assert_eq!(manifest.counts.iter().find(|k| k.kind == SyncKind::Notes).unwrap().count, 2);
    notes::update(
        &live.store,
        UpdateNote {
            id: global.id,
            updated_at: global.updated_at,
            title: None,
            body: Some("백업 뒤 편집".into()),
            position: None,
        },
    )
    .unwrap();
    notes::delete(&live.store, project.id).unwrap();
    restore::activate(&live.store, &unpacked).unwrap();
    assert_eq!(notes::list(&live.store, Some(live.project)).unwrap(), vec![project]);
    assert_eq!(notes::list(&live.store, None).unwrap(), vec![global]);
    assert!(live.store.with(|c| notes::deletion(c, deleted.id)).unwrap().is_some());
}
