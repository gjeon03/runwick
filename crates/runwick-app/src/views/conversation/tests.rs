use super::*;
use crate::state::UiState;
use egui::{Event, FullOutput, PointerButton, Pos2, Shape};
use runwick_core::api::records::*;
use runwick_core::api::sessions::{SessionInfo, Tool};
use uuid::Uuid;

fn seed(app: &mut App, host: HostKey, id: Uuid, tool: Tool, text: &str) {
    let info: SessionInfo = serde_json::from_value(serde_json::json!({
        "session": { "id": id, "project_id": id, "workspace_id": id, "title": "fixture", "title_user_set": false,
        "tool": tool, "cwd": "/fixture", "created_at": "2026-01-01T00:00:00Z", "hidden": false, "archived": false, "env_version": 0 },
        "has_messages": true, "live": null
    })).unwrap();
    app.hub.seed::<SessionsGet>(host, &ById { id }, info);
    app.hub.seed::<RecordsConversationPage>(
        host,
        &ConversationQuery { session_id: id, before: None },
        ConversationPage {
            has_older: false,
            messages: vec![ConversationMessage {
                id: Uuid::new_v4(),
                seq: 1,
                role: Role::Assistant,
                text: text.into(),
                truncated: false,
            }],
        },
    );
}

fn frame(ctx: &egui::Context, app: &mut App, host: HostKey, session: Uuid, events: Vec<Event>) -> FullOutput {
    let mut output = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(390.0, 440.0))),
            events,
            ..Default::default()
        },
        |ui| {
            show(app, ui, host, session, true);
        },
    );
    output.textures_delta.clear();
    output
}

fn label(f: &FullOutput, text: &str) -> Option<Pos2> {
    f.shapes.iter().find_map(|s| match &s.shape {
        Shape::Text(t) if t.galley.text() == text => Some(t.pos + t.galley.size() / 2.0),
        _ => None,
    })
}

fn click(ctx: &egui::Context, app: &mut App, host: HostKey, session: Uuid, at: Pos2) -> FullOutput {
    let button = |pressed| Event::PointerButton {
        pos: at,
        button: PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    };
    frame(ctx, app, host, session, vec![Event::PointerMoved(at)]);
    frame(ctx, app, host, session, vec![button(true)]);
    frame(ctx, app, host, session, vec![button(false)]);
    frame(ctx, app, host, session, vec![])
}

#[test]
fn claude_and_codex_keep_separate_views_for_the_same_id_on_two_hosts() {
    for tool in [Tool::Claude, Tool::Codex] {
        let ctx = egui::Context::default();
        let mut app = App::offline(&ctx);
        let local = HostKey::Local;
        let remote = HostKey::Device(Uuid::new_v4());
        let id = Uuid::new_v4();
        for (host, text) in [(local, "local transcript"), (remote, "remote transcript")] {
            seed(&mut app, host, id, tool, text);
        }
        let local_view = frame(&ctx, &mut app, local, id, vec![]);
        let local_chat = click(&ctx, &mut app, local, id, label(&local_view, "대화").unwrap());
        assert!(label(&local_chat, "local transcript").is_some());
        assert!(label(&local_chat, "remote transcript").is_none());
        let remote_view = frame(&ctx, &mut app, remote, id, vec![]);
        assert!(label(&remote_view, "remote transcript").is_none());
        let remote_chat = click(&ctx, &mut app, remote, id, label(&remote_view, "대화").unwrap());
        assert!(label(&remote_chat, "remote transcript").is_some());
        assert!(label(&remote_chat, "local transcript").is_none());
        let restored = click(&ctx, &mut app, remote, id, label(&remote_chat, "터미널").unwrap());
        assert!(label(&restored, "remote transcript").is_none());
        let ui: UiState = serde_json::from_value(serde_json::to_value(&app.ui).unwrap()).unwrap();
        assert!(ui.shows_conversation((local, id)));
        assert!(!ui.shows_conversation((remote, id)));
    }
}

#[test]
fn applying_to_all_reaches_future_sessions_and_keeps_shell_interactive() {
    let ctx = egui::Context::default();
    let mut app = App::offline(&ctx);
    let host = HostKey::Local;
    let id = Uuid::new_v4();
    seed(&mut app, host, id, Tool::Claude, "first");
    let terminal = frame(&ctx, &mut app, host, id, vec![]);
    let chat = click(&ctx, &mut app, host, id, label(&terminal, "대화").unwrap());
    click(&ctx, &mut app, host, id, label(&chat, "모든 세션에 적용").unwrap());
    assert!(app.ui.conversation_default);
    assert!(app.ui.alternate_session_views.is_empty());
    let future = Uuid::new_v4();
    seed(&mut app, host, future, Tool::Codex, "future");
    assert!(label(&frame(&ctx, &mut app, host, future, vec![]), "future").is_some());
    let shell = Uuid::new_v4();
    seed(&mut app, host, shell, Tool::Shell, "unused");
    let view = frame(&ctx, &mut app, host, shell, vec![]);
    assert!(label(&view, "대화").is_none());
    assert!(label(&view, "unused").is_none());
}

#[test]
fn closing_a_file_preview_returns_to_its_source_tab_and_keeps_the_split() {
    let mut ui = UiState::default();
    let tab_ws = WsKey { host: HostKey::Local, id: Uuid::new_v4() };
    let file_ws = WsKey { host: HostKey::Device(Uuid::new_v4()), id: Uuid::new_v4() };
    ui.selected_ws = Some(tab_ws);
    let source = ui.open_tab(tab_ws, crate::state::TabKind::Terminal { host: tab_ws.host, session: Uuid::new_v4() });
    let neighbor = ui.open_tab(tab_ws, crate::state::TabKind::Start);
    let set = ui.tabset_mut(&tab_ws);
    set.select_tab(source);
    let first = set.focused_pane.unwrap();
    let box_size = Rect::from_min_size(Pos2::ZERO, egui::vec2(1200.0, 800.0));
    set.split_tab(neighbor, first, crate::state::layout::Direction::Right, box_size, egui::vec2(180.0, 100.0)).unwrap();
    set.focused_pane = Some(first);
    ui.open_file_preview(file_ws, "README.md");
    let preview = ui.tabset(&tab_ws).unwrap().focused_tab().unwrap();
    assert!(matches!(ui.focused_tab().map(|t| &t.kind), Some(crate::state::TabKind::Doc { ws, .. }) if *ws == file_ws));
    ui.close_tab(&tab_ws, preview);
    let set = ui.tabset(&tab_ws).unwrap();
    assert_eq!(set.focused_tab(), Some(source));
    assert_eq!(set.pane_tab(first), Some(source));
    assert_eq!(set.pane_count(), 2);
}

#[test]
fn a_file_opens_above_an_assistant_with_no_selected_workspace_or_a_worker_peek() {
    let ctx = egui::Context::default();
    let mut app = App::offline(&ctx);
    let ws = WsKey { host: HostKey::Local, id: Uuid::new_v4() };
    for worker in [false, true] {
        if worker {
            app.ui.selected_ws = Some(ws);
            assert!(crate::views::collab::verify_overlay(&mut app, &format!("peek:{}", Uuid::new_v4())));
        }
        crate::views::docs::open_preview(&mut app, ws, "file.md", false);
        assert!(
            matches!(&app.ui.modal, Some(crate::state::Modal::FilePreview { ws: file_ws, path }) if *file_ws == ws && path == "file.md")
        );
        assert!(app.ui.tabset(&ws).is_none());
        app.ui.modal = None;
    }
}
