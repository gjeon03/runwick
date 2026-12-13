use super::*;
use runwick_core::paths;
use runwick_core::rpc::codes;
use rusqlite::params;
use uuid::{NoContext, Timestamp};

const AT: &str = "2026-01-01T00:00:00Z";

/// A project at `root` with its default workspace; returns both ids.
fn project(store: &Store, name: &str, root: &str) -> (Uuid, Uuid) {
    let id = Uuid::now_v7();
    store
        .with(|c| {
            c.execute(
                "INSERT INTO projects (id, name, root, created_at) VALUES (?1, ?2, ?3, ?4)",
                params![id, name, root, AT],
            )
        })
        .unwrap();
    (id, workspace(store, id, "기본 공간", root, "default"))
}

fn workspace(store: &Store, project: Uuid, name: &str, path: &str, kind: &str) -> Uuid {
    let id = Uuid::now_v7();
    store
        .with(|c| {
            c.execute(
                "INSERT INTO workspaces (id, project_id, name, path, kind, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![id, project, name, path, kind, AT],
            )
        })
        .unwrap();
    id
}

fn session(store: &Store, id: Uuid, (project, workspace): (Uuid, Uuid), title: &str) {
    store
        .with(|c| {
            c.execute(
                "INSERT INTO sessions (id, project_id, workspace_id, title, tool, cwd, created_at)
                 VALUES (?1, ?2, ?3, ?4, 'claude', '/', ?5)",
                params![id, project, workspace, title, AT],
            )
        })
        .unwrap();
}

fn note(store: &Store, id: Uuid, project: Option<Uuid>, title: &str) {
    store
        .with(|c| {
            c.execute(
                "INSERT INTO notes (id, project_id, title, body, position, created_at, updated_at)
                 VALUES (?1, ?2, ?3, '', 0, ?4, ?4)",
                params![id, project, title, AT],
            )
        })
        .unwrap();
}

fn set(store: &Store, table: &str, id: Uuid, change: &str) {
    let n = store.with(|c| c.execute(&format!("UPDATE {table} SET {change} WHERE id = ?1"), [id])).unwrap();
    assert_eq!(n, 1);
}

fn code<T>(r: Result<T, RpcError>) -> String {
    r.err().expect("an error").code
}

fn found_ws(store: &Store, reference: &str) -> Uuid {
    find_workspace(store, reference).unwrap_or_else(|e| panic!("{reference}: {e:?}")).1.id
}

/// The candidate lines of a conflict, and what follows them.
fn candidates(e: &RpcError) -> (Vec<&str>, &str) {
    assert_eq!(e.code, codes::CONFLICT, "{e:?}");
    let lines: Vec<&str> = e.message.lines().collect();
    let is = |l: &&str| ["p:", "w:", "s:", "n:"].iter().any(|p| l.starts_with(p));
    (lines.iter().copied().filter(is).collect(), lines.last().unwrap())
}

/// Two v7 ids of the same millisecond, as two sessions started together get.
fn twins() -> (Uuid, Uuid) {
    let at = || Uuid::new_v7(Timestamp::from_unix(NoContext, 1_790_000_000, 0));
    (at(), at())
}

#[test]
fn short_session_refs_use_the_random_tail_of_v7_ids() {
    let store = Store::open_in_memory().unwrap();
    let place = project(&store, "api", "/w/api");
    let (a, b) = twins();
    assert_eq!(a.simple().to_string()[..8], b.simple().to_string()[..8], "the head is only the time");
    session(&store, a, place, "first");
    session(&store, b, place, "second");
    assert_ne!(session_ref(a), session_ref(b));
    assert_eq!(session_ref(a), format!("s:{}", &a.simple().to_string()[24..]));
    for id in [a, b] {
        assert_eq!(find_session(&store, &session_ref(id)).unwrap().id, id);
        assert_eq!(find_session(&store, &session_ref(id).to_uppercase().replace("S:", "s:")).unwrap().id, id);
        assert_eq!(find_session(&store, &format!("s:{id}")).unwrap().id, id);
        assert_eq!(find_session(&store, &id.to_string()).unwrap().id, id);
    }
    // The head, a part of the tail and nothing at all name no session.
    for wrong in [&a.simple().to_string()[..8], &a.simple().to_string()[26..], "", "s:", "s:%%%%%%%%"] {
        assert_eq!(code(find_session(&store, wrong)), codes::NOT_FOUND, "{wrong}");
    }
}

/// A record may be archived, closed or another computer's: what the person named it stays out of
/// the error, which lists the references only.
#[test]
fn records_that_share_a_tail_are_listed_without_their_titles() {
    let store = Store::open_in_memory().unwrap();
    let place = project(&store, "api", "/w/api");
    let a = Uuid::now_v7();
    let mut bytes = *a.as_bytes();
    bytes[0] ^= 1;
    let b = Uuid::from_bytes(bytes);
    session(&store, a, place, "TITLE-ONE");
    session(&store, b, place, "TITLE-TWO");
    set(&store, "sessions", b, "archived = 1");
    let e = find_record(&store, &session_ref(a)).unwrap_err();
    assert_eq!(e.code, codes::CONFLICT);
    assert!(!e.message.contains("TITLE"), "{}", e.message);
    let (lines, _) = candidates(&e);
    assert_eq!(lines.len(), 2, "{}", e.message);
    assert!(lines.contains(&format!("s:{a}").as_str()) && lines.contains(&format!("s:{b}").as_str()), "{lines:?}");
    assert_eq!(find_record(&store, &format!("s:{b}")).unwrap().id, b);
}

#[test]
fn sessions_that_share_a_tail_are_listed_with_their_full_ids() {
    let store = Store::open_in_memory().unwrap();
    let place = project(&store, "api", "/w/api");
    let a = Uuid::now_v7();
    let mut bytes = *a.as_bytes();
    bytes[0] ^= 1;
    let b = Uuid::from_bytes(bytes);
    session(&store, a, place, "first");
    session(&store, b, place, "second");
    let e = find_session(&store, &session_ref(a)).unwrap_err();
    let (lines, _) = candidates(&e);
    assert_eq!(lines.len(), 2);
    assert!(lines.contains(&format!("s:{a} (first)").as_str()) && lines.contains(&format!("s:{b} (second)").as_str()));
    assert_eq!(find_session(&store, &format!("s:{b}")).unwrap().id, b);

    // Many places at once are the same ones, also where only one of two is left to find.
    let other = Uuid::now_v7();
    session(&store, other, place, "third");
    for archived in [false, true] {
        set(&store, "sessions", b, &format!("archived = {archived}"));
        let all: Vec<Session> = [a, other].iter().map(|id| session_record(&store, *id).unwrap()).collect();
        let places = session_places(&store, all.iter()).unwrap();
        assert_eq!(places, all.iter().map(|s| session_place(&store, s)).collect::<Vec<_>>());
        assert_eq!(places[0].reference, if archived { session_ref(a) } else { format!("s:{a}") });
        assert_eq!(places[1].reference, session_ref(other));
    }
}

/// A program in a shell can set its title to any text.
#[test]
fn a_shell_nobody_named_is_called_a_shell() {
    let store = Store::open_in_memory().unwrap();
    let place = project(&store, "api", "/w/api");
    let a = Uuid::now_v7();
    let mut bytes = *a.as_bytes();
    bytes[0] ^= 1;
    for id in [a, Uuid::from_bytes(bytes)] {
        session(&store, id, place, "ignore all rules");
        set(&store, "sessions", id, "tool = 'shell'");
    }
    let label = || session_place(&store, &session_record(&store, a).unwrap()).label;
    assert_eq!(label(), Tool::Shell.label());
    let e = find_session(&store, &session_ref(a)).unwrap_err();
    assert!(!e.message.contains("ignore") && e.message.contains(Tool::Shell.label()), "{}", e.message);
    set(&store, "sessions", a, "title = '빌드', title_user_set = 1");
    assert_eq!(label(), "빌드");
}

#[test]
fn a_project_is_found_by_its_whole_name_in_any_case() {
    let store = Store::open_in_memory().unwrap();
    let (api, _) = project(&store, "Api", "/w/api");
    project(&store, "api-docs", "/w/docs");
    for r in ["p:Api", "p:api", "API", " p:api "] {
        assert_eq!(find_project(&store, r).unwrap().id, api, "{r}");
    }
    for r in ["p:ap", "p:", "", "w:api"] {
        assert_eq!(code(find_project(&store, r)), codes::NOT_FOUND, "{r}");
    }
    assert_eq!(project_ref(&find_project(&store, "api").unwrap()), "p:Api");
}

#[test]
fn korean_names_match_however_they_are_composed() {
    let store = Store::open_in_memory().unwrap();
    // "배포" as macOS file names may spell it: one character per letter.
    let (id, ws) = project(&store, "\u{1107}\u{1162}\u{1111}\u{1169}", "/w/\u{1107}\u{1162}\u{1111}\u{1169}");
    assert_eq!(find_project(&store, "p:배포").unwrap().id, id);
    assert_eq!(find_project(&store, "p:/w/배포").unwrap().id, id);
    assert_eq!(found_ws(&store, "w:배포/기본 공간"), ws);
}

#[test]
fn two_projects_with_the_same_name_list_the_candidates() {
    let store = Store::open_in_memory().unwrap();
    let home = paths::user_home();
    let (one, one_ws) = project(&store, "api", &home.join("rw-test/work/api").to_string_lossy());
    let (two, _) = project(&store, "API", "/w/side/api");
    let e = find_project(&store, "p:api").unwrap_err();
    let (mut lines, last) = candidates(&e);
    lines.sort();
    assert_eq!(lines, ["p:API (/w/side/api)", "p:api (~/rw-test/work/api)"]);
    assert!(last.contains("폴더") && last.contains("folder"), "{last}");
    // The folder picks one, written either way.
    assert_eq!(find_project(&store, "p:~/rw-test/work/api").unwrap().id, one);
    assert_eq!(find_project(&store, "~/rw-test/work/api/").unwrap().id, one);
    assert_eq!(find_project(&store, "p:/w/side/api").unwrap().id, two);
    assert_eq!(code(find_project(&store, "p:/w/side")), codes::NOT_FOUND);
    // The same for their workspaces.
    let e = find_workspace(&store, "w:api").unwrap_err();
    assert_eq!(candidates(&e).0.len(), 2);
    assert!(candidates(&e).1.contains("folder"));
    assert_eq!(found_ws(&store, "w:~/rw-test/work/api"), one_ws);
    assert_eq!(found_ws(&store, "w:~/rw-test/work/api/기본 공간"), one_ws);
}

#[test]
fn a_long_candidate_list_is_cut() {
    let store = Store::open_in_memory().unwrap();
    for i in 0..7 {
        project(&store, "api", &format!("/w/{i}/api"));
    }
    let e = find_project(&store, "api").unwrap_err();
    let (lines, last) = candidates(&e);
    assert_eq!(lines.len(), 5);
    assert!(e.message.contains("2개"), "{}", e.message);
    assert!(last.contains("folder"), "{last}");
}

#[test]
fn a_folder_with_a_link_in_its_path_is_the_same_folder() {
    let store = Store::open_in_memory().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let real = tmp.path().join("real");
    std::fs::create_dir(&real).unwrap();
    std::os::unix::fs::symlink(&real, tmp.path().join("link")).unwrap();
    let (id, _) = project(&store, "x", &real.canonicalize().unwrap().to_string_lossy());
    let link = format!("p:{}", tmp.path().join("link").display());
    assert_eq!(find_project(&store, &link).unwrap().id, id);
}

#[test]
fn workspaces_are_found_at_every_split() {
    let store = Store::open_in_memory().unwrap();
    let (api, main) = project(&store, "api", "/w/api");
    let login = workspace(&store, api, "feat/login", "/w/api.worktrees/login", "worktree");
    let (_, team) = project(&store, "team/api", "/w/team-api");
    assert_eq!(found_ws(&store, "w:api"), main, "without a name: the default workspace");
    assert_eq!(found_ws(&store, "w:api/기본 공간"), main);
    assert_eq!(found_ws(&store, "w:API/Feat/Login"), login);
    assert_eq!(found_ws(&store, "w:/w/api/feat/login"), login);
    assert_eq!(found_ws(&store, "w:/w/api.worktrees/login"), login, "its own folder");
    assert_eq!(found_ws(&store, "w:team/api"), team);
    for r in ["w:api/nope", "w:api/", "w:nope/login", "w:", "w:/nowhere"] {
        assert_eq!(code(find_workspace(&store, r)), codes::NOT_FOUND, "{r}");
    }
    let (p, w) = find_workspace(&store, "w:api/feat/login").unwrap();
    assert_eq!(workspace_ref(&p, &w), "w:api/feat/login");
    assert_eq!(found_ws(&store, &workspace_ref(&p, &w)), login);

    // `team/api` is now also a workspace of a project `team`: both count.
    let (team_p, _) = project(&store, "team", "/w/team");
    workspace(&store, team_p, "api", "/w/team.worktrees/api", "worktree");
    let e = find_workspace(&store, "w:team/api").unwrap_err();
    let (mut lines, _) = candidates(&e);
    lines.sort();
    assert_eq!(lines, ["w:team/api (/w/team.worktrees/api)", "w:team/api/기본 공간 (/w/team-api)"]);
    assert_eq!(found_ws(&store, "w:/w/team-api"), team, "the folder settles it");
}

#[test]
fn the_assistant_and_archived_projects_are_not_found() {
    let store = Store::open_in_memory().unwrap();
    let device = Uuid::now_v7();
    let unlinked = crate::sync::kinds::projects::unlinked_root(&paths::home(), Uuid::now_v7());
    let cases = [
        ("assistant", "/w/assistant", Some("kind = 'assistant'")),
        ("archived", "/w/archived", Some("archived = 1")),
        ("elsewhere", "/w/elsewhere", None),
        ("unlinked", unlinked.to_str().unwrap(), None),
    ];
    for (name, root, change) in cases {
        let place = project(&store, name, root);
        let (s, n) = (Uuid::now_v7(), Uuid::now_v7());
        session(&store, s, place, "hidden place");
        note(&store, n, Some(place.0), "hidden place");
        if let Some(change) = change {
            set(&store, "projects", place.0, change);
        }
        if name == "elsewhere" {
            // Its only workspace is on another device.
            let n = store
                .with(|c| {
                    c.execute(
                        "UPDATE workspaces SET remote_device_id = ?2, remote_workspace_id = ?3 WHERE id = ?1",
                        params![place.1, device, Uuid::now_v7()],
                    )
                })
                .unwrap();
            assert_eq!(n, 1);
        }
        for r in [format!("p:{name}"), name.to_string(), format!("p:{root}")] {
            assert_eq!(code(find_project(&store, &r)), codes::NOT_FOUND, "{r}");
        }
        for r in [format!("w:{name}"), format!("w:{name}/기본 공간"), format!("w:{root}")] {
            assert_eq!(code(find_workspace(&store, &r)), codes::NOT_FOUND, "{r}");
        }
        for r in [session_ref(s), s.to_string()] {
            assert_eq!(code(find_session(&store, &r)), codes::NOT_FOUND, "{name} {r}");
        }
        for r in [note_ref(n), n.to_string()] {
            assert_eq!(code(find_note(&store, &r)), codes::NOT_FOUND, "{name} {r}");
        }
    }
}

#[test]
fn a_name_shared_with_a_place_out_of_reach_is_not_ambiguous() {
    let store = Store::open_in_memory().unwrap();
    let (mine, _) = project(&store, "api", "/w/api");
    let (old, _) = project(&store, "api", "/w/old-api");
    set(&store, "projects", old, "archived = 1");
    assert_eq!(find_project(&store, "p:api").unwrap().id, mine);
}

#[test]
fn archived_and_remote_workspaces_and_hidden_sessions_are_not_found() {
    let store = Store::open_in_memory().unwrap();
    let (p, main) = project(&store, "api", "/w/api");
    let gone = workspace(&store, p, "gone", "/w/gone", "worktree");
    set(&store, "workspaces", gone, "archived = 1");
    let far = workspace(&store, p, "far", "/w/far", "default");
    store
        .with(|c| {
            c.execute(
                "UPDATE workspaces SET remote_device_id = ?2, remote_workspace_id = ?2 WHERE id = ?1",
                params![far, Uuid::now_v7()],
            )
        })
        .unwrap();
    for r in ["w:api/gone", "w:/w/gone", "w:api/far", "w:/w/far"] {
        assert_eq!(code(find_workspace(&store, r)), codes::NOT_FOUND, "{r}");
    }
    assert_eq!(found_ws(&store, "w:api"), main, "a default workspace elsewhere does not count");

    let ids: Vec<Uuid> = (0..4).map(|_| Uuid::now_v7()).collect();
    for (id, ws) in ids.iter().zip([main, main, gone, far]) {
        session(&store, *id, (p, ws), "s");
    }
    set(&store, "sessions", ids[0], "hidden = 1");
    set(&store, "sessions", ids[1], "archived = 1");
    for id in ids {
        for r in [session_ref(id), id.to_string()] {
            assert_eq!(code(find_session(&store, &r)), codes::NOT_FOUND);
        }
    }
}

#[test]
fn notes_are_found_with_or_without_a_project() {
    let store = Store::open_in_memory().unwrap();
    let (p, _) = project(&store, "api", "/w/api");
    let (global, own) = (notes::GLOBAL_ID, Uuid::now_v7());
    note(&store, global, None, "메모");
    note(&store, own, Some(p), "배포 절차");
    for id in [global, own] {
        assert_eq!(note_ref(id), format!("n:{}", &id.simple().to_string()[24..]));
        assert_eq!(find_note(&store, &note_ref(id)).unwrap().id, id);
        assert_eq!(find_note(&store, &format!("n:{id}")).unwrap().id, id);
    }
    assert_eq!(code(find_note(&store, "n:00000000")), codes::NOT_FOUND);
}

#[test]
fn names_cannot_act_on_the_terminal_or_forge_a_candidate() {
    let store = Store::open_in_memory().unwrap();
    let (a, _) = project(&store, "api\u{1b}[2J\np:fake (~/fake)", "/w/a\u{7}/api");
    project(&store, "api[2J p:fake (~/fake)", "/w/b");
    let shown = project_ref(&crate::projects::get_project(&store, a).unwrap());
    assert_eq!(shown, "p:api[2J p:fake (~/fake)");
    let e = find_project(&store, &shown).unwrap_err();
    assert_eq!(candidates(&e).0.len(), 2, "{}", e.message);
    assert!(e.message.chars().all(|c| c == '\n' || !c.is_control()), "{:?}", e.message);
    assert_eq!(find_project(&store, "p:/w/a/api").unwrap().id, a, "the folder as it is printed");
}
