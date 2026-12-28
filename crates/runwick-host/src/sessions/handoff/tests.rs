use super::*;
use crate::host::{Client, Host};
use crate::router::Router;
use crate::sessions::{record, rt::Rt, term::Size};
use crate::store::Store;
use runwick_core::api::host::HostInfo;
use runwick_core::api::projects::ById;
use runwick_core::api::records::{Anchor, ContextQuery, RecordsContext};
use runwick_core::api::sessions::{Phase, SessionsHandoff, StartErrorKind, Tool};
use runwick_core::rpc::Method;
use rusqlite::params;
use std::sync::{Arc, atomic::Ordering};
use uuid::Uuid;

fn session() -> Session {
    serde_json::from_value(serde_json::json!({
        "id": Uuid::nil(), "project_id": Uuid::nil(), "workspace_id": Uuid::nil(),
        "title": "원래 작업", "title_user_set": true, "tool": "claude", "provider_conv_id": null,
        "parent_id": null, "role": null, "cwd": "/work/한글 폴더", "created_at": "2026-01-01T00:00:00Z",
        "last_active_at": "2026-01-02T00:00:00Z", "ended_at": null, "exit_code": null,
        "hidden": true, "archived": false, "env_version": 0
    }))
    .unwrap()
}

fn message(seq: i64, role: Role, text: &str) -> Message {
    let s = session();
    Message {
        id: Uuid::from_u128(seq as u128 + 1),
        session_id: s.id,
        project_id: s.project_id,
        workspace_id: s.workspace_id,
        role,
        text: text.into(),
        at: s.created_at,
        collected_at: s.created_at,
        seq,
        sidechain: false,
        tool_name: None,
    }
}

fn pin(index: u128, text: &str) -> Pin {
    let s = session();
    Pin {
        id: Uuid::from_u128(index),
        kind: PinKind::Message,
        title: format!("pin-{index:02}"),
        note: String::new(),
        text: text.into(),
        message_id: None,
        session_id: Some(s.id),
        project_id: Some(s.project_id),
        session_title: s.title,
        tool: Some(s.tool),
        source_at: s.created_at,
        created_at: s.created_at + chrono::Duration::seconds(index as i64),
        updated_at: s.created_at,
        source_available: false,
    }
}

#[test]
fn ordered_sections_skip_tools_and_do_not_repeat_the_first_request() {
    let messages = vec![
        message(4, Role::Assistant, "마지막 답변"),
        message(0, Role::Tool, "도구 소음"),
        message(3, Role::User, "다음 요청"),
        message(1, Role::User, "처음 요청 원문"),
        message(2, Role::Assistant, "첫 답변"),
    ];
    let pins = vec![pin(2, "두 번째 핀"), pin(1, "첫 번째 핀")];
    let out = text(&session(), &messages, &pins);
    assert!(out.starts_with(HEADER));
    assert!(out.ends_with(FOOTER));
    assert!(out.contains(
        "원래 세션: 원래 작업 · Claude Code · 2026-01-01T00:00:00+00:00 ~ 2026-01-02T00:00:00+00:00 · /work/한글 폴더"
    ));
    assert_eq!(out.matches("처음 요청 원문").count(), 1);
    assert!(!out.contains("도구 소음"));
    let ordered = [
        "## 처음 요청",
        "## 핀",
        "pin-01",
        "pin-02",
        "## 최근 대화",
        "[AI]\n첫 답변",
        "[사람]\n다음 요청",
        "[AI]\n마지막 답변",
    ];
    let positions: Vec<_> = ordered.iter().map(|part| out.find(part).unwrap()).collect();
    assert!(positions.windows(2).all(|p| p[0] < p[1]));
    assert!(!out.contains("개 생략"));
}

#[test]
fn pins_are_message_pins_only_oldest_ten_and_optional() {
    let mut pins: Vec<_> = (0..12).rev().map(|i| pin(i, "고정 내용")).collect();
    pins[11].kind = PinKind::Terminal;
    pins[10].kind = PinKind::Excerpt;
    pins.push(pin(12, "열한 번째 메시지 핀"));
    let out = text(&session(), &[], &pins);
    assert!(!out.contains("pin-00"));
    assert!(!out.contains("pin-01"));
    assert!(out.contains("pin-02"));
    assert!(out.contains("pin-11"));
    assert!(!out.contains("pin-12"));
    assert!(out.find("pin-02").unwrap() < out.find("pin-11").unwrap());
    assert!(!text(&session(), &[], &[]).contains("## 핀"));
    assert!(!text(&session(), &[], &pins[10..12]).contains("## 핀"));
}

#[test]
fn each_section_truncates_by_characters_and_keeps_its_marker() {
    let first = "가🙂".repeat(3_000);
    let answer = "나🚀".repeat(3_000);
    let pinned = "다💡".repeat(3_000);
    let out =
        text(&session(), &[message(0, Role::User, &first), message(1, Role::Assistant, &answer)], &[pin(0, &pinned)]);
    for (body, limit) in [(&first, 4_000), (&answer, 3_000), (&pinned, 2_000)] {
        let expected = clip(body, limit);
        assert_eq!(expected.chars().count(), limit);
        assert!(expected.ends_with(CUT));
        assert!(out.contains(&expected));
    }
    assert!(out.chars().count() <= MAX_CHARS);
}

#[test]
fn large_multibyte_inputs_keep_latest_messages_and_exact_omission_count() {
    let messages: Vec<_> =
        (0..100).map(|i| message(i, Role::User, &format!("message-{i:03}:{}", "한🙂".repeat(4_000)))).collect();
    for pins in [Vec::new(), (0..10).map(|i| pin(i, &"핀🚀".repeat(4_000))).collect()] {
        let out = text(&session(), &messages, &pins);
        assert!(out.chars().count() <= MAX_CHARS);
        assert_eq!(out.matches("message-000:").count(), 1);
        let included = (1..100).filter(|i| out.contains(&format!("message-{i:03}:"))).count();
        assert!(out.contains(&format!("…(앞의 메시지 {}개 생략)", 99 - included)));
        if included > 0 {
            assert!(out.contains("message-099:"));
            for i in 100 - included..99 {
                assert!(
                    out.find(&format!("message-{i:03}:")).unwrap()
                        < out.find(&format!("message-{:03}:", i + 1)).unwrap()
                );
            }
        }
        assert!(out.ends_with(FOOTER));
    }
    let mut s = session();
    s.title = "제".repeat(50_000);
    s.cwd = "폴".repeat(50_000);
    let mut pins: Vec<_> = (0..20).map(|i| pin(i, &"핀".repeat(50_000))).collect();
    for p in &mut pins {
        p.title = "제".repeat(50_000);
    }
    let out = text(&s, &messages, &pins);
    assert!(out.chars().count() <= MAX_CHARS);
    assert!(out.contains(" · Claude Code · 2026-01-01T00:00:00+00:00 ~ 2026-01-02T00:00:00+00:00 · "));
    assert!(out.contains(&clip(&s.cwd, 2_000)));
}

fn fixture(tool: Tool) -> (Ctx, Router, Uuid, Arc<Rt>) {
    let store = Store::open_in_memory().unwrap();
    let s = session();
    store.with(|c| {
        c.execute("INSERT INTO projects (id, name, root, created_at) VALUES (?1, 'handoff', '/missing-handoff-workspace', '2026-01-01T00:00:00Z')", [s.project_id])?;
        c.execute("INSERT INTO workspaces (id, project_id, name, path, kind, created_at) VALUES (?1, ?2, 'default', '/missing-handoff-workspace', 'default', '2026-01-01T00:00:00Z')", params![s.workspace_id, s.project_id])?;
        Ok(())
    }).unwrap();
    record::insert(&store, &Session { tool, ..s.clone() }, &Origin::default()).unwrap();
    store.with(|c| {
        c.execute("INSERT INTO messages (id, session_id, project_id, workspace_id, provider_msg_id, seq, role, text, at, collected_at) VALUES (?1, ?2, ?3, ?4, 'first', 0, 'user', '처음 요청', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')", params![Uuid::new_v4(), s.id, s.project_id, s.workspace_id])?;
        c.execute("INSERT INTO pins (id, kind, title, text, session_id, source_at, created_at, updated_at) VALUES (?1, 'message', '기억', '핀 내용', ?2, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')", params![Uuid::new_v4(), s.id])?;
        Ok(())
    }).unwrap();
    let host = Host::new(
        HostInfo {
            host_id: Uuid::new_v4(),
            device_name: "test".into(),
            version: runwick_core::VERSION.into(),
            os: "test".into(),
            arch: "test".into(),
            home: "/test".into(),
            started_at: runwick_core::now(),
            pid: std::process::id(),
            client_id: 1,
            build: String::new(),
        },
        store,
    );
    let rt = Arc::new(Rt::new(s.id, tool, Size::clamped(80, 24)));
    rt.lock().phase = Phase::Exited;
    rt.lock().ever_ran = true;
    host.sessions.rts.lock().unwrap().insert(s.id, rt.clone());
    let (tx, _) = tokio::sync::mpsc::unbounded_channel();
    let client = Arc::new(Client::new(1, tx));
    client.interactive.store(true, Ordering::Relaxed);
    let mut router = Router::default();
    crate::sessions::register(&mut router);
    crate::records::register(&mut router);
    (Ctx { host, client }, router, s.id, rt)
}

async fn call<M: Method>(ctx: &Ctx, router: &Router, params: M::Params) -> Result<M::Output, RpcError> {
    let v = router.dispatch(ctx.clone(), M::NAME, serde_json::to_value(params).unwrap()).await?;
    Ok(serde_json::from_value(v).unwrap())
}

fn request(id: Uuid) -> HandoffSession {
    HandoffSession { id, cols: 80, rows: 24 }
}

#[tokio::test]
async fn handoff_creates_a_linked_session_and_leaves_the_source_unchanged_even_on_launch_failure() {
    for tool in [Tool::Claude, Tool::Codex] {
        let (ctx, router, id, _) = fixture(tool);
        let before = record::get(&ctx.host.store, id).unwrap().session;
        let records_before = crate::records::handoff_records(&ctx.host.store, id).unwrap();
        let new = call::<SessionsHandoff>(&ctx, &router, request(id)).await.unwrap();
        assert_ne!(new.session.id, id);
        assert_eq!(new.session.source_session_id, Some(id));
        assert_eq!(new.session.title, "원래 작업 (이어서)");
        assert!(new.session.title_user_set);
        assert_eq!(new.session.tool, tool);
        assert_eq!(new.session.workspace_id, before.workspace_id);
        assert_eq!(new.session.parent_id, None);
        assert_eq!(new.live.unwrap().error_kind, Some(StartErrorKind::FolderMissing));
        assert_eq!(record::get(&ctx.host.store, id).unwrap().session, before);
        assert_eq!(crate::records::handoff_records(&ctx.host.store, id).unwrap(), records_before);
        for (session, target, source) in [(new.session.id, id, true), (id, new.session.id, false)] {
            let context = call::<RecordsContext>(
                &ctx,
                &router,
                ContextQuery { anchor: Anchor::SessionEnd { id: session }, before: 30, after: 0 },
            )
            .await
            .unwrap();
            assert_eq!(context.handoff_links.len(), 1);
            assert_eq!(context.handoff_links[0].session_id, target);
            assert_eq!(context.handoff_links[0].source, source);
        }
    }
}

#[tokio::test]
async fn handoff_refuses_non_windows_running_shell_empty_and_resumable_sessions() {
    let (ctx, router, id, rt) = fixture(Tool::Claude);
    ctx.client.interactive.store(false, Ordering::Relaxed);
    assert_eq!(call::<SessionsHandoff>(&ctx, &router, request(id)).await.unwrap_err().code, codes::DENIED);
    assert_eq!(start(ctx.clone(), request(id)).await.unwrap_err().code, codes::DENIED);
    ctx.client.interactive.store(true, Ordering::Relaxed);
    for phase in [Phase::Starting, Phase::Running] {
        rt.lock().phase = phase;
        assert!(call::<SessionsHandoff>(&ctx, &router, request(id)).await.is_err());
    }
    rt.lock().phase = Phase::Exited;
    record::set_conv_id(&ctx.host.store, id, Some("existing-conversation")).unwrap();
    assert!(call::<SessionsHandoff>(&ctx, &router, request(id)).await.is_err());
    rt.lock().error = Some((StartErrorKind::NotResumable, "재개 불가".into()));
    assert!(call::<SessionsHandoff>(&ctx, &router, request(id)).await.is_ok());
    let (shell, router, id, _) = fixture(Tool::Shell);
    assert!(call::<SessionsHandoff>(&shell, &router, request(id)).await.is_err());
    let (empty, router, id, _) = fixture(Tool::Codex);
    empty.host.store.with(|c| c.execute("DELETE FROM messages", [])).unwrap();
    assert!(call::<SessionsHandoff>(&empty, &router, request(id)).await.is_err());
    assert_eq!(crate::sessions::session_info(&empty.host, id).unwrap().session.source_session_id, None);
}

/// Hand `id` off in a real folder with a `claude` that records what it gets: the new session,
/// and then `HANDOFF_VALUE`, the folder and the arguments its CLI saw.
async fn hand_off_to_a_recorder(
    ctx: &Ctx,
    router: &Router,
    id: Uuid,
    temp: &std::path::Path,
) -> (SessionInfo, Vec<String>) {
    use crate::sessions::env::EnvOverlay;
    use std::os::unix::fs::PermissionsExt;
    let bin = temp.join("claude");
    let output = temp.join("argv");
    std::fs::write(&bin, "#!/bin/sh\nprintf '%s\\0' \"$HANDOFF_VALUE\" \"$PWD\" \"$@\" > \"$HANDOFF_CAPTURE\"\n")
        .unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let dir = temp.to_str().unwrap().to_owned();
    ctx.host.store.with(|c| c.execute("UPDATE workspaces SET path = ?1", [&dir])).unwrap();
    let output_path = output.to_str().unwrap().to_owned();
    ctx.host.sessions.set_env_hook(Arc::new(move |_| EnvOverlay {
        version: 7,
        set: vec![
            ("PATH".into(), dir.clone()),
            ("HANDOFF_VALUE".into(), "configured".into()),
            ("HANDOFF_CAPTURE".into(), output_path.clone()),
        ],
        unset: Vec::new(),
    }));
    let new = call::<SessionsHandoff>(ctx, router, request(id)).await.unwrap();
    assert!(new.live.as_ref().unwrap().error.is_none(), "{:?}", new.live);
    // Leaves as soon as the run ended. The first start of a new program can take seconds on a
    // busy computer.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while ctx.host.sessions.live(&ctx.host, new.session.id).is_none_or(|l| l.phase != Phase::Exited) {
        assert!(std::time::Instant::now() < deadline, "the run did not end");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let bytes = std::fs::read(output).unwrap();
    let seen = bytes.split(|b| *b == 0).filter(|b| !b.is_empty());
    (new, seen.map(|b| String::from_utf8(b.to_vec()).unwrap()).collect())
}

#[tokio::test]
async fn handoff_runs_with_the_normal_environment_and_prompt() {
    let (ctx, router, id, _) = fixture(Tool::Claude);
    let temp = tempfile::tempdir().unwrap();
    let (messages, pins) = crate::records::handoff_records(&ctx.host.store, id).unwrap();
    let original = crate::sessions::session_record(&ctx.host.store, id).unwrap();
    let prompt = text(&original, &messages, &pins);
    assert!(prompt.contains("핀 내용"));
    let (new, argv) = hand_off_to_a_recorder(&ctx, &router, id, temp.path()).await;
    assert_eq!(new.session.env_version, 7);
    assert_eq!(argv[0], "configured");
    assert_eq!(std::path::Path::new(&argv[1]).canonicalize().unwrap(), temp.path().canonicalize().unwrap());
    assert_eq!(argv.last(), Some(&prompt));
    assert_eq!(argv.len(), 8);
    assert_eq!(argv[2..4], ["--permission-mode", "bypassPermissions"]);
    assert_eq!(argv[6], "--");
    assert_eq!(
        call::<runwick_core::api::sessions::SessionsGet>(&ctx, &router, ById { id }).await.unwrap().session,
        original
    );
}

#[tokio::test]
async fn the_assistants_conversation_is_handed_off_without_pins() {
    let (ctx, router, id, _) = fixture(Tool::Claude);
    ctx.host.store.tx(|tx| crate::assistant::mark(tx, id)).unwrap();
    let temp = tempfile::tempdir().unwrap();
    let (new, argv) = hand_off_to_a_recorder(&ctx, &router, id, temp.path()).await;
    assert!(crate::assistant::is_assistant(&ctx.host.store, &new.session));
    let prompt = argv.last().unwrap();
    assert!(prompt.contains("처음 요청"), "{prompt}");
    assert!(!prompt.contains("## 핀") && !prompt.contains("핀 내용"), "{prompt}");
}
