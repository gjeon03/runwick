use super::*;
use crate::client::HostKey;
use crate::shell::center;
use crate::state::Tab;
use crate::state::layout::Axis;
use egui::{Event, Modifiers, PointerButton, Pos2, Shape};

fn workspace(app: &mut App) -> WsKey {
    let ws = WsKey { host: HostKey::Local, id: uuid::Uuid::nil() };
    app.ui.selected_ws = Some(ws);
    app.ui.sidebar_collapsed = true;
    let set = app.ui.tabset_mut(&ws);
    set.tabs = (1..=3).map(|id| Tab { id, kind: TabKind::Start }).collect();
    set.select_tab(1);
    ws
}

struct Frame {
    output: egui::FullOutput,
    dividers: Vec<egui::Response>,
}

fn frame(ctx: &egui::Context, app: &mut App, ws: WsKey, size: Vec2, events: Vec<Event>) -> Frame {
    let input =
        egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)), events, ..Default::default() };
    let mut dividers = Vec::new();
    let mut output = ctx.run_ui(input, |ui| {
        center::prepare_panes(app, ctx);
        let (body, min) = dimensions(app);
        let geometry = app.ui.tabset(&ws).unwrap().geometry(body, min);
        show(app, ui, ws, body);
        for divider in geometry.dividers {
            let id = ui.scope_id().with(("pane-divider", ws, &divider.path, divider.index));
            if let Some(response) = ctx.read_response(id) {
                dividers.push(response);
            }
        }
    });
    output.textures_delta.clear();
    Frame { output, dividers }
}

fn pointer_button(pos: Pos2, pressed: bool) -> Event {
    Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE }
}

fn text_rects(shape: &Shape, text: &str, output: &mut Vec<Rect>) {
    match shape {
        Shape::Text(shape) if shape.galley.text() == text => {
            output.push(Rect::from_min_size(shape.pos, shape.galley.size()));
        }
        Shape::Vec(shapes) => {
            for shape in shapes {
                text_rects(shape, text, output);
            }
        }
        _ => {}
    }
}

fn labels(frame: &Frame, text: &str) -> Vec<Rect> {
    let mut rects = Vec::new();
    for shape in &frame.output.shapes {
        text_rects(&shape.shape, text, &mut rects);
    }
    rects
}

fn drag_divider(direction: Direction) {
    let ctx = egui::Context::default();
    let mut app = App::offline(&ctx);
    let ws = workspace(&mut app);
    let window = Vec2::new(1400.0, 1000.0);
    frame(&ctx, &mut app, ws, window, vec![]);
    let (body, min) = dimensions(&app);
    let first = app.ui.tabset(&ws).unwrap().focused_pane.unwrap();
    let second = app.ui.tabset_mut(&ws).split_tab(2, first, direction, body, min).unwrap();
    app.ui.tabset_mut(&ws).focused_pane = Some(first);
    let baseline = frame(&ctx, &mut app, ws, window, vec![]);
    let before = app.ui.tabset(&ws).unwrap().geometry(body, min);
    let divider = &before.dividers[0];
    assert_eq!(divider.axis.length(divider.rect.size()), 1.0);
    assert_eq!(baseline.dividers.len(), 1);
    assert_eq!(divider.axis.length(baseline.dividers[0].rect.size()), 7.0);
    assert_eq!(baseline.dividers[0].rect, divider.handle());

    let offset = match divider.axis {
        Axis::Horizontal => Vec2::new(2.5, 0.0),
        Axis::Vertical => Vec2::new(0.0, 2.5),
    };
    let press = divider.rect.center() + offset;
    assert!(!divider.rect.contains(press));
    assert!(divider.handle().contains(press));
    frame(&ctx, &mut app, ws, window, vec![Event::PointerMoved(press)]);
    frame(&ctx, &mut app, ws, window, vec![pointer_button(press, true)]);
    assert!(app.shell.center.resizing, "the wider handle must suppress PTY resizing on press");
    assert!(!app.shell.center.resize_released);
    assert_eq!(app.ui.tabset(&ws).unwrap().focused_pane, Some(first));

    let movement = match divider.axis {
        Axis::Horizontal => Vec2::new(45.0, 0.0),
        Axis::Vertical => Vec2::new(0.0, 45.0),
    };
    let dragged = press + movement;
    frame(&ctx, &mut app, ws, window, vec![Event::PointerMoved(dragged)]);
    let after = app.ui.tabset(&ws).unwrap().geometry(body, min);
    let growth = divider.axis.length(after.pane(first).unwrap().size())
        - divider.axis.length(before.pane(first).unwrap().size());
    assert!((growth - 45.0).abs() < 0.01, "{direction:?} handle drag changed size by {growth}");
    assert!(app.shell.center.resizing);
    assert!(
        divider.axis.length(after.pane(second).unwrap().size())
            < divider.axis.length(before.pane(second).unwrap().size())
    );

    let held = app.ui.tabset(&ws).unwrap().clone();
    frame(&ctx, &mut app, ws, window, vec![]);
    assert!(app.shell.center.resizing, "holding still must keep PTY resizing suppressed");
    assert!(!app.shell.center.resize_released);
    assert_eq!(app.ui.tabset(&ws).unwrap(), &held);

    frame(&ctx, &mut app, ws, window, vec![pointer_button(dragged, false)]);
    assert!(!app.shell.center.resizing);
    assert!(app.shell.center.resize_released, "prepare_panes must signal the final PTY resize");
    assert_eq!(app.ui.tabset(&ws).unwrap(), &held);
    frame(&ctx, &mut app, ws, window, vec![]);
    assert!(!app.shell.center.resize_released, "release is a single-frame signal");
}

#[test]
fn horizontal_divider_drag_uses_wide_handle_and_defers_resizes_until_release() {
    drag_divider(Direction::Right);
}

#[test]
fn vertical_divider_drag_uses_wide_handle_and_defers_resizes_until_release() {
    drag_divider(Direction::Down);
}

#[test]
fn narrow_render_preserves_tree_and_next_pane_button_changes_only_focus() {
    let ctx = egui::Context::default();
    let mut app = App::offline(&ctx);
    let ws = workspace(&mut app);
    let wide = Vec2::new(1400.0, 1000.0);
    let narrow = Vec2::new(500.0, 1000.0);
    frame(&ctx, &mut app, ws, wide, vec![]);
    let (body, min) = dimensions(&app);
    let first = app.ui.tabset(&ws).unwrap().focused_pane.unwrap();
    let second = app.ui.tabset_mut(&ws).split_tab(2, first, Direction::Right, body, min).unwrap();
    let initial = app.ui.tabset(&ws).unwrap().clone();
    let full = frame(&ctx, &mut app, ws, wide, vec![]);
    assert_eq!(labels(&full, "바꾸기").len(), 2);

    let hidden = frame(&ctx, &mut app, ws, narrow, vec![]);
    assert_eq!(app.ui.tabset(&ws).unwrap(), &initial);
    assert_eq!(labels(&hidden, "바꾸기").len(), 1);
    assert_eq!(labels(&hidden, "다른 칸 1개가 숨겨져 있어요").len(), 1);
    let next = labels(&hidden, "다음 칸 보기");
    assert_eq!(next.len(), 1);
    let position = next[0].center();
    frame(&ctx, &mut app, ws, narrow, vec![Event::PointerMoved(position)]);
    frame(&ctx, &mut app, ws, narrow, vec![pointer_button(position, true)]);
    frame(&ctx, &mut app, ws, narrow, vec![pointer_button(position, false)]);
    let set = app.ui.tabset(&ws).unwrap();
    assert_eq!(initial.focused_pane, Some(second));
    assert_eq!(set.focused_pane, Some(first));
    assert_eq!(set.layout, initial.layout);
    assert_eq!(set.tabs, initial.tabs);
    assert!(!set.zoomed);
    let restored = frame(&ctx, &mut app, ws, wide, vec![]);
    assert_eq!(labels(&restored, "바꾸기").len(), 2);
    assert!(labels(&restored, "다음 칸 보기").is_empty());
    assert_eq!(app.ui.tabset(&ws).unwrap().layout, initial.layout);
}

#[test]
fn zoom_render_displays_only_focused_pane_without_rewriting_tree() {
    let ctx = egui::Context::default();
    let mut app = App::offline(&ctx);
    let ws = workspace(&mut app);
    let window = Vec2::new(1400.0, 1000.0);
    frame(&ctx, &mut app, ws, window, vec![]);
    let (body, min) = dimensions(&app);
    let first = app.ui.tabset(&ws).unwrap().focused_pane.unwrap();
    app.ui.tabset_mut(&ws).split_tab(2, first, Direction::Down, body, min).unwrap();
    let original = app.ui.tabset(&ws).unwrap().clone();
    perform(&mut app, Command::Zoom);
    let zoomed = frame(&ctx, &mut app, ws, window, vec![]);
    assert_eq!(labels(&zoomed, "바꾸기").len(), 1);
    assert!(labels(&zoomed, "다음 칸 보기").is_empty());
    let set = app.ui.tabset(&ws).unwrap();
    assert!(set.zoomed);
    assert_eq!(set.layout, original.layout);
    assert_eq!(set.focused_pane, original.focused_pane);
    perform(&mut app, Command::Zoom);
    let restored = frame(&ctx, &mut app, ws, window, vec![]);
    assert_eq!(labels(&restored, "바꾸기").len(), 2);
    assert_eq!(app.ui.tabset(&ws).unwrap(), &original);
}

#[test]
fn strip_drag_uses_each_pane_edges_center_and_disabled_preview() {
    for (offset, zone_label, direction) in [
        (Vec2::new(0.1, 0.5), "왼쪽에 열기", Some(Direction::Left)),
        (Vec2::new(0.9, 0.5), "오른쪽에 열기", Some(Direction::Right)),
        (Vec2::new(0.5, 0.1), "위에 열기", Some(Direction::Up)),
        (Vec2::new(0.5, 0.9), "아래에 열기", Some(Direction::Down)),
        (Vec2::new(0.5, 0.5), "여기에 열기", None),
    ] {
        let ctx = egui::Context::default();
        let mut app = App::offline(&ctx);
        let ws = workspace(&mut app);
        let window = Vec2::new(1800.0, 1200.0);
        frame(&ctx, &mut app, ws, window, vec![]);
        let (body, min) = dimensions(&app);
        app.ui.tabset_mut(&ws).split_tab(2, 1, Direction::Right, body, min);
        app.ui.tabset_mut(&ws).focused_pane = Some(2);
        frame(&ctx, &mut app, ws, window, vec![]);
        let rect = app.ui.tabset(&ws).unwrap().geometry(body, min).pane(1).unwrap();
        let pos = rect.min + rect.size() * offset;
        let outside = Pos2::new(body.left() + 20.0, body.top() - 10.0);
        frame(&ctx, &mut app, ws, window, vec![Event::PointerMoved(outside), pointer_button(outside, true)]);
        egui::DragAndDrop::set_payload(&ctx, crate::shell::tabs::TabDrag { ws, id: 3 });
        let preview = frame(&ctx, &mut app, ws, window, vec![Event::PointerMoved(pos)]);
        assert_eq!(labels(&preview, zone_label).len(), 1, "{zone_label}");
        frame(&ctx, &mut app, ws, window, vec![pointer_button(pos, false)]);
        let set = app.ui.tabset(&ws).unwrap();
        assert_eq!(set.focused_tab(), Some(3));
        assert_eq!(set.pane_count(), if direction.is_some() { 3 } else { 2 });
        assert_eq!(set.pane_tab(2), Some(2), "drop must target hovered pane, not focused pane");
    }
    let ctx = egui::Context::default();
    let mut app = App::offline(&ctx);
    let ws = workspace(&mut app);
    let window = Vec2::new(500.0, 900.0);
    frame(&ctx, &mut app, ws, window, vec![]);
    let before = app.ui.tabset(&ws).unwrap().clone();
    let (body, _) = dimensions(&app);
    let pos = Pos2::new(body.right() - 10.0, body.center().y);
    egui::DragAndDrop::set_payload(&ctx, crate::shell::tabs::TabDrag { ws, id: 2 });
    let preview = frame(&ctx, &mut app, ws, window, vec![Event::PointerMoved(pos)]);
    assert_eq!(labels(&preview, "칸이 너무 작아요").len(), 1);
    frame(&ctx, &mut app, ws, window, vec![pointer_button(pos, false)]);
    assert_eq!(app.ui.tabset(&ws).unwrap(), &before);
}

#[test]
fn header_click_focuses_small_motion_does_not_drag_and_drag_swaps_on_release() {
    let ctx = egui::Context::default();
    let mut app = App::offline(&ctx);
    let ws = workspace(&mut app);
    let window = Vec2::new(1400.0, 1000.0);
    frame(&ctx, &mut app, ws, window, vec![]);
    let (body, min) = dimensions(&app);
    app.ui.tabset_mut(&ws).split_tab(2, 1, Direction::Right, body, min);
    frame(&ctx, &mut app, ws, window, vec![]);
    let geometry = app.ui.tabset(&ws).unwrap().geometry(body, min);
    let header = geometry.pane(1).unwrap().min + Vec2::new(60.0, HEADER / 2.0);
    let target = geometry.pane(2).unwrap().center();
    frame(&ctx, &mut app, ws, window, vec![Event::PointerMoved(header)]);
    frame(&ctx, &mut app, ws, window, vec![pointer_button(header, true)]);
    let near = header + Vec2::new(1.0, 0.0);
    frame(&ctx, &mut app, ws, window, vec![Event::PointerMoved(near)]);
    assert!(!egui::DragAndDrop::has_any_payload(&ctx));
    frame(&ctx, &mut app, ws, window, vec![pointer_button(near, false)]);
    assert_eq!(app.ui.tabset(&ws).unwrap().focused_pane, Some(1));
    let before = app.ui.tabset(&ws).unwrap().clone();
    frame(&ctx, &mut app, ws, window, vec![pointer_button(near, true)]);
    frame(&ctx, &mut app, ws, window, vec![Event::PointerMoved(target)]);
    assert!(egui::DragAndDrop::has_payload_of_type::<super::drag::PaneDrag>(&ctx));
    assert_eq!(app.ui.tabset(&ws).unwrap(), &before);
    frame(&ctx, &mut app, ws, window, vec![pointer_button(target, false)]);
    assert_eq!(app.ui.tabset(&ws).unwrap().panes(), [(1, 2), (2, 1)]);
    assert_eq!(app.ui.tabset(&ws).unwrap().focused_pane, Some(2));
}

#[test]
fn escape_and_release_outside_panes_cancel_drag_without_mutation() {
    for escape in [false, true] {
        let ctx = egui::Context::default();
        let mut app = App::offline(&ctx);
        let ws = workspace(&mut app);
        let window = Vec2::new(1400.0, 1000.0);
        frame(&ctx, &mut app, ws, window, vec![]);
        let (body, _) = dimensions(&app);
        let before = app.ui.tabset(&ws).unwrap().clone();
        let pos = body.center();
        egui::DragAndDrop::set_payload(&ctx, crate::shell::tabs::TabDrag { ws, id: 2 });
        frame(&ctx, &mut app, ws, window, vec![Event::PointerMoved(pos)]);
        let events = if escape {
            vec![Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            }]
        } else {
            let outside = Pos2::new(body.left() - 10.0, body.center().y);
            vec![Event::PointerMoved(outside), pointer_button(outside, false)]
        };
        frame(&ctx, &mut app, ws, window, events);
        assert!(!egui::DragAndDrop::has_any_payload(&ctx));
        frame(&ctx, &mut app, ws, window, vec![pointer_button(pos, false)]);
        assert_eq!(app.ui.tabset(&ws).unwrap(), &before);
    }
}

type SessionInput = (uuid::Uuid, Vec<u8>);

/// A local pair of sockets stands in for the device. Its peer captures the same framed
/// session IDs and bytes as the host receives, without starting a shell or an agent.
#[derive(Clone, Default)]
struct FourWorkerHost {
    sessions: Vec<runwick_core::api::sessions::SessionInfo>,
    legacy: bool,
    inputs: std::sync::Arc<std::sync::Mutex<Vec<SessionInput>>>,
    attachments: std::sync::Arc<std::sync::Mutex<Vec<(uuid::Uuid, bool)>>>,
}

struct FourWorkerWriter {
    host: FourWorkerHost,
    reply: std::os::unix::net::UnixStream,
}

impl crate::client::Transport for FourWorkerHost {
    fn open(&self) -> std::io::Result<(Box<dyn std::io::Read + Send>, Box<dyn crate::client::FrameWriter>)> {
        let (reader, reply) = std::os::unix::net::UnixStream::pair()?;
        Ok((Box::new(reader), Box::new(FourWorkerWriter { host: self.clone(), reply })))
    }

    fn describe(&self) -> String {
        "시험 기기".into()
    }
}

impl crate::client::FrameWriter for FourWorkerWriter {
    fn frame(&mut self, bytes: Vec<u8>, _: Option<std::time::Instant>) -> std::io::Result<()> {
        use runwick_core::rpc::{Message, ResBody};
        use runwick_core::wire::{Decoder, Frame as WireFrame, write_frame};
        let mut decoder = Decoder::new();
        decoder.push(&bytes);
        match decoder.next_frame().unwrap().unwrap() {
            WireFrame::RunInput { session, run, data } => {
                assert_eq!(
                    self.host.sessions.iter().find(|s| s.session.id == session).unwrap().live.as_ref().unwrap().run,
                    Some(run)
                );
                self.host.inputs.lock().unwrap().push((session, data));
            }
            WireFrame::Message(Message::Req { id, method, params }) => {
                let value = match method.as_str() {
                    "host.hello" => serde_json::json!({
                        "host_id": uuid::Uuid::from_u128(99), "device_name": "시험 기기", "version": "test",
                        "os": "test", "arch": "test", "home": "", "started_at": "2026-12-01T00:00:00Z",
                        "pid": 1, "client_id": 77
                    }),
                    "sessions.attach_observed" if self.host.legacy => {
                        let error = runwick_core::RpcError::new(runwick_core::rpc::codes::UNKNOWN_METHOD, "old host");
                        write_frame(
                            &mut self.reply,
                            &WireFrame::Message(Message::Res { id, body: ResBody::Err(error) }),
                        )
                        .unwrap();
                        return Ok(());
                    }
                    "sessions.attach" | "sessions.attach_observed" => {
                        let session: uuid::Uuid = serde_json::from_value(params["id"].clone()).unwrap();
                        self.host.attachments.lock().unwrap().push((session, params["interactive"].as_bool().unwrap()));
                        let live =
                            self.host.sessions.iter().find(|s| s.session.id == session).unwrap().live.as_ref().unwrap();
                        if let Some(prompt) = &live.attention {
                            write_frame(
                                &mut self.reply,
                                &WireFrame::Output { session, data: prompt.text.as_bytes().to_vec() },
                            )
                            .unwrap();
                        }
                        serde_json::to_value(live).unwrap()
                    }
                    _ => return Ok(()),
                };
                write_frame(&mut self.reply, &WireFrame::Message(Message::Res { id, body: ResBody::Ok(value) }))
                    .unwrap();
            }
            WireFrame::Input { .. } => panic!("a window must never send untagged input"),
            _ => {}
        }
        Ok(())
    }
}

#[test]
fn one_reply_reaches_only_the_selected_worker_of_two_waiting_in_four_panes() {
    use crate::client::HostKey;
    use runwick_core::api::projects::ById;
    use runwick_core::api::sessions::{SessionInfo, SessionQuery, SessionsGet, SessionsList};
    use std::time::{Duration, Instant};
    use uuid::Uuid;
    let ctx = egui::Context::default();
    let mut app = App::offline(&ctx);
    app.ui = serde_json::from_str(include_str!("fixtures/four-pane-ui.json")).unwrap();
    let local = app.ui.selected_ws.unwrap();
    let host = HostKey::Device(Uuid::from_u128(99));
    let ws = WsKey { host, id: local.id };
    let mut set = app.ui.tabset(&local).unwrap().clone();
    let mut device = FourWorkerHost::default();
    let at = "2026-12-01T00:00:00Z";
    for tab in &mut set.tabs {
        let id = Uuid::from_u128(tab.id as u128);
        tab.kind = TabKind::Terminal { host, session: id };
        let question = match tab.id {
            2 => Some(("approval", "테스트 실행을 승인할까요?")),
            4 => Some(("choice", "어느 브랜치를 사용할까요?")),
            _ => None,
        };
        let info: SessionInfo = serde_json::from_value(serde_json::json!({
            "session": {"id":id, "project_id":Uuid::nil(), "workspace_id":ws.id, "title":format!("작업자 {}",tab.id),
                "title_user_set":true,"tool":"claude","cwd":"/test","created_at":at,"hidden":false,"archived":false,"env_version":0},
            "live":{"id":id,"phase":"running","busy":question.is_none(),"attention":question.map(|(kind,text)|serde_json::json!({"kind":kind,"text":text,"since":at})),
                "cols":80,"rows":24,"run":{"instance":Uuid::from_u128(99),"seq":1},"input_owner_client":77,"unread":false}
        })).unwrap();
        app.hub.seed::<SessionsGet>(host, &ById { id }, info.clone());
        device.sessions.push(info);
    }
    set.focused_pane = Some(1);
    *app.ui.tabset_mut(&ws) = set;
    app.ui.selected_ws = Some(ws);
    app.ui.sidebar_collapsed = true;
    for workspace_id in [None, Some(ws.id)] {
        app.hub.seed::<SessionsList>(
            host,
            &SessionQuery { workspace_id, include_hidden: true, ..Default::default() },
            device.sessions.clone(),
        );
    }
    // A separate assistant confirmation is pending while both worker prompts are on screen.
    use runwick_core::api::assistant::{AssistantCards, AssistantGet, AssistantState, Card, CardKind, CardStatus};
    let assistant_id = Uuid::from_u128(5);
    let mut assistant = device.sessions[0].clone();
    assistant.session.id = assistant_id;
    assistant.live.as_mut().unwrap().id = assistant_id;
    app.hub.seed::<AssistantGet>(
        HostKey::Local,
        &(),
        AssistantState {
            project_id: Some(assistant.session.project_id),
            workspace_id: Some(ws.id),
            conversations: vec![assistant],
        },
    );
    app.hub.seed::<AssistantCards>(
        HostKey::Local,
        &ById { id: assistant_id },
        vec![Card {
            id: Uuid::from_u128(6),
            assistant_id,
            kind: CardKind::NoteAdd,
            status: CardStatus::Waiting,
            summary: "검토 메모 추가".into(),
            detail: None,
            error: None,
            target: Default::default(),
            created_at: at.parse().unwrap(),
            decided_at: None,
            can_undo: false,
            items: Vec::new(),
        }],
    );
    let inputs = device.inputs.clone();
    let device = std::sync::Arc::new(device);
    app.hub.connect(host, device.clone());
    let deadline = Instant::now() + Duration::from_secs(5);
    while !app.hub.state(host).is_connected() {
        assert!(Instant::now() < deadline, "mock handshake timed out");
        std::thread::yield_now();
    }
    let size = Vec2::new(1600.0, 1000.0);
    frame(&ctx, &mut app, ws, size, vec![]);
    loop {
        let (_, tasks) = app.hub.pump();
        for task in tasks {
            task(&mut app);
        }
        frame(&ctx, &mut app, ws, size, vec![]);
        if (1..=4).all(|n| crate::terminal::attached_live(&app, host, Uuid::from_u128(n)).is_some()) {
            break;
        }
        assert!(Instant::now() < deadline, "four terminals did not attach");
        std::thread::yield_now();
    }
    frame(&ctx, &mut app, ws, size, vec![]);
    assert_eq!(crate::views::assistant::cards::asking(&mut app), vec![assistant_id]);
    let (body, min) = dimensions(&app);
    let geometry = app.ui.tabset(&ws).unwrap().geometry(body, min);
    let groups = crate::views::activity::session_groups(&mut app);
    assert_eq!(attention::Attention::decide(app.ui.tabset(&ws).unwrap(), &groups, false).rings, vec![2, 4]);
    // Independent prompts, each answered with one click followed by text and Enter.
    for (pane, answer) in [(4, "기능 브랜치"), (2, "테스트 승인")] {
        let pos = geometry.pane(pane).unwrap().center();
        frame(&ctx, &mut app, ws, size, vec![Event::PointerMoved(pos), pointer_button(pos, true)]);
        frame(&ctx, &mut app, ws, size, vec![pointer_button(pos, false)]);
        let submit = Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        frame(&ctx, &mut app, ws, size, vec![Event::Text(answer.into()), submit]);
        let session = Uuid::from_u128(pane as u128);
        assert_eq!(app.ui.tabset(&ws).unwrap().focused_pane, Some(pane));
        assert_eq!(crate::terminal::focused_session(&app), Some((host, session)));
        assert_eq!(std::mem::take(&mut *inputs.lock().unwrap()), vec![(session, format!("{answer}\r").into_bytes())]);
    }
    assert_eq!(crate::views::assistant::cards::asking(&mut app), vec![assistant_id]);
    // Keyboard events stay out of every terminal while the shell-close dialog is open.
    crate::shell::actions::close_tab_as(&mut app, ws, 2, Some(crate::shell::actions::CloseRun::Ask));
    assert!(app.shell.modal.close_shell.is_some());
    frame(
        &ctx,
        &mut app,
        ws,
        size,
        vec![
            Event::Text("확인 창".into()),
            Event::Key {
                key: egui::Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            },
        ],
    );
    assert!(inputs.lock().unwrap().is_empty());
    app.shell.modal.close_shell = None;
    // After a connection loss the same worker appears in the read-only collaboration preview.
    // Inspect the actual attach request, as a host can grant input on an interactive attach.
    let id = Uuid::from_u128(2);
    crate::terminal::on_event(&mut app, host, crate::client::EVENT_CONN_LOST, &serde_json::Value::Null);
    app.hub.disconnect(host);
    device.attachments.lock().unwrap().clear();
    app.hub.connect(host, device.clone());
    let until = Instant::now() + Duration::from_secs(5);
    while !app.hub.state(host).is_connected() {
        assert!(Instant::now() < until, "second handshake timed out");
        std::thread::yield_now();
    }
    ctx.run_ui(egui::RawInput::default(), |ui| crate::terminal::show_readonly(&mut app, ui, host, id))
        .textures_delta
        .clear();
    while device.attachments.lock().unwrap().is_empty() {
        assert!(Instant::now() < until, "preview did not attach");
        std::thread::yield_now();
    }
    assert_eq!(*device.attachments.lock().unwrap(), [(id, false)]);
    assert!(crate::terminal::attached_live(&app, host, id).is_none());
    app.hub.disconnect(host);

    let legacy =
        std::sync::Arc::new(FourWorkerHost { legacy: true, sessions: device.sessions.clone(), ..Default::default() });
    app.terms = Default::default();
    app.hub.connect(host, legacy.clone());
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        let (_, tasks) = app.hub.pump();
        for task in tasks {
            task(&mut app);
        }
        frame(&ctx, &mut app, ws, size, vec![]);
        if legacy.attachments.lock().unwrap().len() == 4
            && (1..=4).all(|n| crate::terminal::live(&app, host, Uuid::from_u128(n)).is_some())
        {
            break;
        }
        assert!(Instant::now() < until, "legacy snapshots did not arrive");
        std::thread::yield_now();
    }
    assert!(legacy.attachments.lock().unwrap().iter().all(|(_, interactive)| !interactive));
    frame(&ctx, &mut app, ws, size, vec![Event::Text("legacy".into())]);
    assert!(legacy.inputs.lock().unwrap().is_empty());
    assert!(crate::terminal::attached_live(&app, host, id).is_none());
    app.hub.disconnect(host);
}

/// The pane keeps the keyboard for a terminal; the box of a chat must get it instead.
#[test]
fn the_box_of_a_chat_gets_the_keyboard_of_its_pane() {
    use crate::views::assistant::chat::tests::{draft, open};
    use runwick_core::api::chat::{Mode, Turn};
    use runwick_core::api::sessions::Tool;
    let ctx = egui::Context::default();
    let mut app = App::offline(&ctx);
    app.ui.conversation_default = true;
    let ws = workspace(&mut app);
    let ids = [0, 1].map(|_| crate::views::conversation::tests::run(&mut app, Tool::Claude, None, false, false));
    for (tab, session) in app.ui.tabset_mut(&ws).tabs.iter_mut().zip(ids) {
        tab.kind = TabKind::Terminal { host: ws.host, session };
    }
    ids.iter().for_each(|id| open(&mut app, *id, Mode::Chat, true, Turn::Idle, vec![]));
    let size = Vec2::new(1000.0, 700.0);
    let text = |app: &mut App, events: Vec<Event>, text: &str| {
        frame(&ctx, app, ws, size, events);
        (0..3).for_each(|_| _ = frame(&ctx, app, ws, size, vec![]));
        frame(&ctx, app, ws, size, vec![Event::Text(text.into())]);
    };
    text(&mut app, vec![], "a");
    assert_eq!(draft(&app, ids[0]), "a", "shown for the first time");
    let empty = Pos2::new(500.0, 150.0);
    text(&mut app, vec![Event::PointerMoved(empty), pointer_button(empty, true), pointer_button(empty, false)], "b");
    assert_eq!(draft(&app, ids[0]), "ab", "after a press on an empty place of the chat");
    let shown = frame(&ctx, &mut app, ws, size, vec![]);
    let view = labels(&shown, "대화")[0].center();
    frame(&ctx, &mut app, ws, size, vec![Event::PointerMoved(view), pointer_button(view, true)]);
    text(&mut app, vec![pointer_button(view, false)], "c");
    assert_eq!(draft(&app, ids[0]), "abc", "after a press on the view that is shown");
    for (tab, id, word) in [(2, ids[1], "x"), (1, ids[0], "d")] {
        app.ui.tabset_mut(&ws).select_tab(tab);
        app.shell.center.focus_content = true;
        ctx.memory_mut(|m| m.request_focus(egui::Id::unique("center-pane-focus")));
        text(&mut app, vec![], word);
        assert!(draft(&app, id).ends_with(word), "after its tab was chosen");
    }
}

/// A switch takes a while; what the person types meanwhile stays where they went to type it.
#[test]
fn a_chat_that_gets_ready_leaves_the_keyboard_where_the_person_went() {
    use crate::views::assistant::chat::{self, tests::draft, tests::open};
    use runwick_core::api::chat::{Mode, Turn};
    use runwick_core::api::sessions::Tool;
    let ctx = egui::Context::default();
    let mut app = App::offline(&ctx);
    app.ui.conversation_default = true;
    let ws = workspace(&mut app);
    let ids = [0, 1].map(|_| crate::views::conversation::tests::run(&mut app, Tool::Claude, None, false, false));
    for (tab, session) in app.ui.tabset_mut(&ws).tabs.iter_mut().zip(ids) {
        tab.kind = TabKind::Terminal { host: ws.host, session };
    }
    ids.iter().for_each(|id| open(&mut app, *id, Mode::Chat, true, Turn::Idle, vec![]));
    let size = Vec2::new(1400.0, 800.0);
    frame(&ctx, &mut app, ws, size, vec![]);
    let (body, min) = dimensions(&app);
    let first = app.ui.tabset(&ws).unwrap().focused_pane.unwrap();
    let second = app.ui.tabset_mut(&ws).split_tab(2, first, Direction::Right, body, min).unwrap();
    app.ui.tabset_mut(&ws).focused_pane = Some(second);
    let settle = |app: &mut App| (0..4).for_each(|_| _ = frame(&ctx, app, ws, size, vec![]));
    app.shell.center.focus_content = true;
    ctx.memory_mut(|m| m.request_focus(egui::Id::unique("center-pane-focus")));
    settle(&mut app);
    frame(&ctx, &mut app, ws, size, vec![Event::Text("a".into())]);
    // The other one is ready now.
    chat::focus(&mut app, ids[0]);
    settle(&mut app);
    frame(&ctx, &mut app, ws, size, vec![Event::Text("b".into())]);
    assert_eq!((draft(&app, ids[0]), draft(&app, ids[1])), ("", "ab"));
    // A press on its view goes to its pane, and so does the keyboard.
    let shown = frame(&ctx, &mut app, ws, size, vec![]);
    let views = labels(&shown, "대화");
    let left = views.iter().min_by(|a, b| a.left().total_cmp(&b.left())).unwrap().center();
    frame(&ctx, &mut app, ws, size, vec![Event::PointerMoved(left), pointer_button(left, true)]);
    frame(&ctx, &mut app, ws, size, vec![pointer_button(left, false)]);
    settle(&mut app);
    assert_eq!(app.ui.tabset(&ws).unwrap().focused_pane, Some(first));
    frame(&ctx, &mut app, ws, size, vec![Event::Text("c".into())]);
    assert_eq!((draft(&app, ids[0]), draft(&app, ids[1])), ("c", "ab"));
    // Another field, as that of a note beside it, keeps it too.
    crate::views::assistant::chat::tests::left_behind(&mut app, uuid::Uuid::from_u128(77));
    let note = egui::Id::unique("a note");
    egui::text_edit::TextEditState::default().store(&ctx, note);
    ctx.memory_mut(|m| m.request_focus(note));
    chat::focus(&mut app, ids[0]);
    frame(&ctx, &mut app, ws, size, vec![Event::Text("d".into())]);
    assert_eq!(draft(&app, ids[0]), "c");
}
