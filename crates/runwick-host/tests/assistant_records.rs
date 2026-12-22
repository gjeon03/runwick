//! What the assistant reads of conversation records (`ctl.read`, `ctl.search`): what the person
//! and the agents wrote, of finished work too, and never another assistant conversation.

use runwick_core::api::assistant::*;
use runwick_core::api::ctl::*;
use runwick_core::api::projects::{ProjectUpdate, ProjectsUpdate};
use runwick_core::api::records::Role;
use runwick_core::api::sessions::*;
use runwick_core::rpc::codes;
use runwick_host::assistant::refs;
use uuid::Uuid;

mod common;
use common::assistant::*;
use common::*;

const AT: &str = "2026-01-01T00:00:00.000Z";

/// A session that has a record and no run.
fn record_session(t: &T, ws: Uuid, title: &str) -> Session {
    let (p, _) = places(t, ws);
    let id = Uuid::now_v7();
    t.host
        .store
        .with(|c| {
            c.execute(
                "INSERT INTO sessions (id, project_id, workspace_id, title, title_user_set, tool, cwd, created_at)
                 VALUES (?1, ?2, ?3, ?4, 1, 'claude', '/', ?5)",
                rusqlite::params![id, p.id, ws, title, AT],
            )
        })
        .unwrap();
    runwick_host::sessions::session_record(&t.host.store, id).unwrap()
}

/// A line of a session's record, `seq` minutes into the day.
fn line(t: &T, s: &Session, seq: i64, role: &str, text: &str, sidechain: bool) {
    let at = format!("2026-01-01T{:02}:{:02}:00.000Z", seq / 60 % 24, seq % 60);
    let tool = (role == "tool").then_some("Bash");
    t.host
        .store
        .with(|c| {
            c.execute(
                "INSERT INTO messages (id, session_id, project_id, workspace_id, provider_msg_id, seq, role, text, at,
                                       collected_at, sidechain, tool_name)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9, ?10, ?11)",
                rusqlite::params![
                    Uuid::now_v7(),
                    s.id,
                    s.project_id,
                    s.workspace_id,
                    format!("m{seq}"),
                    seq,
                    role,
                    text,
                    at,
                    sidechain,
                    tool
                ],
            )
        })
        .unwrap();
}

fn read(target: &str, last: u32) -> ReadLast {
    ReadLast { target: target.into(), last }
}

fn search(text: &str) -> SearchText {
    SearchText { text: text.into() }
}

/// What the commands print for a session they read.
fn reference(t: &T, s: &Session) -> String {
    refs::record_place(&t.host.store, s).reference
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn read_returns_the_last_lines_in_order_and_search_finds_them() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let me = assistant(&t).await;
    let s = record_session(&t, ws, "로그인\u{200b} 작업");
    for i in 1..=30 {
        let role = if i % 2 == 1 { "user" } else { "assistant" };
        line(&t, &s, i * 10, role, &format!("line {i} needle"), false);
        // What a tool printed and what a subagent wrote are no lines of the conversation.
        line(&t, &s, i * 10 + 1, "tool", "needle from a tool", false);
        line(&t, &s, i * 10 + 2, "assistant", "needle of a subagent", true);
    }
    let target = reference(&t, &s);
    let cards = cards_of(&t, me).await.len();
    let texts = |r: &ReadLines| r.lines.iter().map(|l| l.text.clone()).collect::<Vec<_>>();
    let expected = |from: i64, to: i64| (from..=to).map(|i| format!("line {i} needle")).collect::<Vec<_>>();

    let r = ctl::<CtlRead>(&t, me, read(&target, 0)).await.unwrap();
    assert_eq!((texts(&r), r.more), (expected(11, 30), true));
    assert_eq!((r.place.reference.as_str(), r.place.label.as_str()), (target.as_str(), "로그인 작업"));
    assert!(r.lines.windows(2).all(|w| w[0].at < w[1].at && w[0].role != w[1].role));
    assert_eq!((r.lines[0].role, r.lines[19].role), (Role::User, Role::Assistant));
    let r = ctl::<CtlRead>(&t, me, read(&target, 5)).await.unwrap();
    assert_eq!((texts(&r), r.more), (expected(26, 30), true));
    for last in [30, 200, 5000] {
        let r = ctl::<CtlRead>(&t, me, read(&target, last)).await.unwrap();
        assert_eq!((texts(&r), r.more), (expected(1, 30), false), "{last}");
    }
    assert_eq!(cards_of(&t, me).await.len(), cards, "reading leaves no card");

    // Long texts are cut, and what draws nothing is left out.
    line(&t, &s, 400, "assistant", &format!("{}needle", "가".repeat(5000)), false);
    line(&t, &s, 410, "user", "\u{202e}evil\u{200b} needle\x1b[31m red", false);
    let r = ctl::<CtlRead>(&t, me, read(&target, 2)).await.unwrap();
    assert_eq!((r.lines[0].cut, r.lines[0].text.chars().count()), (true, 4000));
    assert!(r.lines[0].text.chars().all(|c| c == '가'));
    assert_eq!((r.lines[1].cut, r.lines[1].text.as_str()), (false, "evil needle[31m red"));

    let found = ctl::<CtlSearch>(&t, me, search("needle")).await.unwrap();
    assert_eq!((found.total, found.hits.len(), found.incomplete), (32, 20, 0));
    assert!(found.hits.windows(2).all(|w| w[0].at > w[1].at), "newest first");
    let first = &found.hits[0];
    assert_eq!((first.role, first.tool, first.in_reach), (Role::User, Tool::Claude, true));
    assert_eq!((first.session.reference.as_str(), first.snippet.as_str()), (target.as_str(), "evil needle[31m red"));
    assert_eq!(first.project, places(&t, ws).0.name);
    assert!(found.hits.iter().all(|h| h.role != Role::Tool && !h.snippet.contains("subagent")));
    let card = cards_of(&t, me).await.remove(0);
    assert_eq!((card.kind, card.summary.as_str()), (CardKind::Results, "\"needle\" 검색 32건"));
    assert_eq!(card.items.len(), 1, "one item for each session");
    assert_eq!((card.items[0].label.as_str(), card.items[0].target.clone()), ("로그인 작업", target_of(&s)));

    // A second session, and a phrase.
    let other = record_session(&t, ws, "다른 작업");
    line(&t, &other, 1000, "assistant", "the needle and thread", false);
    let found = ctl::<CtlSearch>(&t, me, search("\"needle and\"")).await.unwrap();
    assert_eq!((found.total, found.hits[0].session.reference.clone()), (1, reference(&t, &other)));
    let found = ctl::<CtlSearch>(&t, me, search("needle")).await.unwrap();
    assert_eq!(found.total, 33);
    let results: Vec<Card> = cards_of(&t, me).await.into_iter().filter(|c| c.kind == CardKind::Results).collect();
    assert_eq!(results.iter().map(|c| c.items.len()).collect::<Vec<_>>(), [2, 1, 1], "one for each search");
    for empty in ["", "  \n"] {
        let e = ctl::<CtlSearch>(&t, me, search(empty)).await.unwrap_err();
        assert_eq!(e.code, codes::INVALID);
    }
    let nothing = ctl::<CtlSearch>(&t, me, search("haystack")).await.unwrap();
    assert_eq!((nothing.total, nothing.hits.len()), (0, 0));
    let e = ctl::<CtlRead>(&t, me, read("s:00000000", 0)).await.unwrap_err();
    assert_eq!(e.code, codes::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn finished_work_can_be_read_but_not_operated() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let (gone_ws, _) = t.repo();
    let me = assistant(&t).await;
    let open = record_session(&t, ws, "열린 세션");
    let archived = record_session(&t, ws, "보관한 세션");
    t.call::<SessionsUpdate>(SessionUpdate { id: archived.id, archived: Some(true), ..Default::default() })
        .await
        .unwrap();
    let closed = record_session(&t, ws, "닫은 탭");
    t.call::<SessionsUpdate>(SessionUpdate { id: closed.id, hidden: Some(true), ..Default::default() }).await.unwrap();
    let in_archived_project = record_session(&t, gone_ws, "보관한 프로젝트");
    let project = places(&t, gone_ws).0.id;
    t.call::<ProjectsUpdate>(ProjectUpdate { id: project, archived: Some(true), ..Default::default() }).await.unwrap();
    // A removed worktree leaves its workspace archived.
    let removed = record_session(&t, ws, "지운 worktree");
    let space = Uuid::now_v7();
    t.host
        .store
        .with(|c| {
            c.execute(
                "INSERT INTO workspaces (id, project_id, name, path, kind, archived, created_at)
                 VALUES (?1, ?2, 'gone', '/nowhere', 'worktree', 1, ?3)",
                rusqlite::params![space, removed.project_id, AT],
            )?;
            c.execute("UPDATE sessions SET workspace_id = ?1 WHERE id = ?2", rusqlite::params![space, removed.id])
        })
        .unwrap();
    // Synced from another computer: a record that never runs here, in the project's own workspace.
    let synced = record_session(&t, ws, "다른 컴퓨터");
    t.host
        .store
        .with(|c| {
            c.execute(
                "UPDATE sessions SET origin_host = ?1, origin_device = 'Mac mini' WHERE id = ?2",
                rusqlite::params![Uuid::now_v7(), synced.id],
            )
        })
        .unwrap();
    let finished = [&archived, &closed, &in_archived_project, &removed, &synced];
    for (i, s) in finished.iter().chain([&&open]).enumerate() {
        line(&t, s, i as i64, "assistant", &format!("finished work {i}"), false);
    }

    let found = ctl::<CtlSearch>(&t, me, search("finished")).await.unwrap();
    assert_eq!(found.total, 6);
    for s in finished {
        let r = ctl::<CtlRead>(&t, me, read(&s.id.to_string(), 0)).await.unwrap();
        assert_eq!(r.lines.len(), 1, "{}", s.title);
        let target = r.place.reference.clone();
        let short = ctl::<CtlRead>(&t, me, read(&target, 0)).await.unwrap();
        assert_eq!(short.place, r.place, "the printed reference leads back");
        let hit = found.hits.iter().find(|h| h.session.reference == target).unwrap();
        assert!(!hit.in_reach, "{}", s.title);
        // Reading is not operating it.
        let e = ctl::<CtlSend>(&t, me, SendText { target: target.clone(), text: "hello".into() }).await.unwrap_err();
        assert_eq!(e.code, codes::NOT_FOUND, "{}", s.title);
        let e = ctl::<CtlWait>(&t, me, WaitTurn { target: target.clone(), timeout_secs: 1 }).await.unwrap_err();
        assert_eq!(e.code, codes::NOT_FOUND, "{}", s.title);
        let e = ctl::<CtlShow>(&t, me, Target { target }).await.unwrap_err();
        assert_eq!(e.code, codes::NOT_FOUND, "{}", s.title);
    }
    let hit = found.hits.iter().find(|h| h.session.reference == reference(&t, &open)).unwrap();
    assert!(hit.in_reach);
    // The list of sessions shows only what the other commands reach.
    let listed = ctl::<CtlSessions>(&t, me, SessionsIn::default()).await.unwrap();
    let listed: Vec<&str> = listed.iter().map(|r| r.place.label.as_str()).collect();
    assert_eq!(listed, ["열린 세션"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_assistants_own_conversations_are_never_found() {
    let t = T::new();
    let (ws, _dir) = t.repo();
    let me = assistant(&t).await;
    let earlier = assistant(&t).await;
    let worker = t
        .call::<runwick_core::api::collab::CollabDelegate>(runwick_core::api::collab::Delegate {
            parent_id: Some(me),
            workspace_id: None,
            tool: Tool::Codex,
            role: None,
            title: None,
            prompt: "stay open".into(),
            split: None,
            key: None,
            source: runwick_core::api::collab::Source::Agent,
            cols: 100,
            rows: 30,
        })
        .await
        .unwrap()
        .worker
        .session;
    // Another computer's assistant conversation, as a sync leaves it.
    let (project, space) = (Uuid::now_v7(), Uuid::now_v7());
    let root = runwick_core::paths::home().join("unlinked").join(project.to_string());
    let theirs = Uuid::now_v7();
    t.host
        .store
        .with(|c| {
            c.execute(
                "INSERT INTO projects (id, name, root, kind, created_at) VALUES (?1, 'Runwick 비서', ?2, 'assistant', ?3)",
                rusqlite::params![project, root.to_string_lossy(), AT],
            )?;
            c.execute(
                "INSERT INTO workspaces (id, project_id, name, path, kind, created_at) VALUES (?1, ?2, 'w', ?3, 'default', ?4)",
                rusqlite::params![space, project, root.to_string_lossy(), AT],
            )?;
            c.execute(
                "INSERT INTO sessions (id, project_id, workspace_id, title, tool, cwd, created_at, origin_host, origin_device)
                 VALUES (?1, ?2, ?3, 's', 'claude', '/', ?4, ?5, 'Mac mini')",
                rusqlite::params![theirs, project, space, AT, Uuid::now_v7()],
            )
        })
        .unwrap();
    let session = |id| runwick_host::sessions::session_record(&t.host.store, id).unwrap();
    let conversations = [session(me), session(earlier), session(theirs)];
    for (i, s) in conversations.iter().enumerate() {
        line(&t, s, i as i64, "user", "secret plan", false);
        // Their records count as incomplete nowhere either.
        t.host
            .store
            .with(|c| {
                c.execute("INSERT INTO record_sources (session_id, path, state) VALUES (?1, '/none', 'error')", [s.id])
            })
            .unwrap();
        for target in [s.id.to_string(), format!("s:{}", &s.id.simple().to_string()[24..])] {
            let e = ctl::<CtlRead>(&t, me, read(&target, 0)).await.unwrap_err();
            assert_eq!(e.code, codes::NOT_FOUND, "{target}");
        }
    }
    let found = ctl::<CtlSearch>(&t, me, search("secret")).await.unwrap();
    assert_eq!((found.total, found.hits.len(), found.incomplete), (0, 0, 0));
    // A worker in the assistant's folder is a session as any other.
    line(&t, &worker, 1, "assistant", "secret plan, done", false);
    let found = ctl::<CtlSearch>(&t, me, search("secret plan")).await.unwrap();
    assert_eq!((found.total, found.hits[0].session.reference.clone()), (1, reference(&t, &worker)));
    let r = ctl::<CtlRead>(&t, me, read(&worker.id.to_string(), 0)).await.unwrap();
    assert_eq!(r.lines.len(), 1);
    let _ = ws;
}
