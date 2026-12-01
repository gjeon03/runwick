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
