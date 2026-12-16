//! Click the close glyph through the real tab strip, including the press and release frames.
use super::*;
use crate::client::HostKey;
use egui::{Event, Modifiers, PointerButton};

fn click_close(active: TabId, target: TabId, hover_frames: usize) -> (Vec<TabId>, Option<TabId>) {
    let ctx = egui::Context::default();
    let mut app = App::offline(&ctx);
    let ws = WsKey { host: HostKey::Local, id: uuid::Uuid::nil() };
    let set = app.ui.tabset_mut(&ws);
    set.tabs = (1..=3).map(|id| Tab { id, kind: TabKind::Start }).collect();
    set.select_tab(active);

    let mut frame = |events| {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1000.0, 38.0))),
            events,
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| show(&mut app, ui, ws));
        output.textures_delta.clear();
        output
    };
    let initial = frame(vec![]);
    let glyph = initial
        .shapes
        .iter()
        .find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.text() == icons::X => {
                Some(Rect::from_min_size(text.pos, text.galley.size()).center())
            }
            _ => None,
        })
        .expect("active tab paints its close glyph");
    // A 1000-point bar gives each of three tabs the full 220-point width.
    let pos = glyph + Vec2::new((target as f32 - active as f32) * 220.0, 0.0);
    for _ in 0..hover_frames {
        frame(vec![Event::PointerMoved(pos)]);
    }
    for pressed in [true, false] {
        frame(vec![
            Event::PointerMoved(pos),
            Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE },
        ]);
    }
    let set = app.ui.tabset(&ws).unwrap();
    (set.tabs.iter().map(|t| t.id).collect(), set.focused_tab())
}

#[test]
fn close_targets_the_tab_under_the_pointer_at_any_position() {
    let mut failures = vec![];
    for (active, target) in [(3, 3), (2, 2), (3, 2), (1, 2), (3, 1), (1, 3)] {
        for frames in 0..5 {
            let (remaining, focus) = click_close(active, target, frames);
            let expected = (1..=3).filter(|&id| id != target).collect::<Vec<_>>();
            if remaining != expected || (active != target && focus != Some(active)) {
                failures.push((active, target, frames, remaining, focus));
            }
        }
    }
    assert!(failures.is_empty(), "active, target, hover frames, remaining tabs, focus: {failures:?}");
}

#[test]
fn tab_strip_and_panes_reuse_the_workspace_index_until_the_host_replies_again() {
    use crate::views::assistant::tests::conversation;
    use runwick_core::api::sessions::Tool;
    let first = conversation(Tool::Codex, 0, None);
    let id = first.session.id;
    let mut updated = first.clone();
    updated.session.title = "새 이름".into();
    let records = Arc::new(vec![first]);
    let mut cached = Arc::default();
    let original = SessionMap::update(&mut cached, records.clone());
    for _ in 0..120 {
        assert!(Arc::ptr_eq(&original, &SessionMap::update(&mut cached, records.clone())));
    }
    let refreshed = SessionMap::update(&mut cached, Arc::new(vec![updated]));
    assert!(!Arc::ptr_eq(&original, &refreshed));
    assert_eq!(refreshed.get(&id).unwrap().session.title, "새 이름");
    assert!(SessionMap::update(&mut cached, Arc::new(vec![])).get(&id).is_none());
}
