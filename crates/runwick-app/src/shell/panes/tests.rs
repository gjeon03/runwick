use super::*;
use crate::client::HostKey;
use crate::shell::{center, split_picker};
use crate::state::{TabKind, WsKey};
use egui::{Event, Key, Modifiers, Pos2};

fn workspace(app: &mut App) -> WsKey {
    let ws = WsKey { host: HostKey::Local, id: uuid::Uuid::nil() };
    app.ui.selected_ws = Some(ws);
    app.ui.open_tab(ws, TabKind::Start);
    ws
}

fn input(events: Vec<Event>) -> egui::RawInput {
    egui::RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1400.0, 1000.0))),
        events,
        ..Default::default()
    }
}

fn key(key: Key) -> Event {
    Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }
}

#[test]
fn cancelling_picker_preserves_tree_focus_zoom_and_tabs() {
    let ctx = egui::Context::default();
    let mut app = App::offline(&ctx);
    let ws = workspace(&mut app);
    let before = app.ui.tabset(&ws).unwrap().clone();
    let mut output = ctx.run_ui(input(vec![]), |_| {
        center::prepare_panes(&mut app, &ctx);
        perform(&mut app, Command::Split(Direction::Down));
        assert!(app.shell.center.picker_open());
        split_picker::show(&mut app, &ctx);
        assert_eq!(app.ui.tabset(&ws).unwrap(), &before);
    });
    output.textures_delta.clear();
    let mut output = ctx.run_ui(input(vec![key(Key::Escape)]), |_| {
        split_picker::show(&mut app, &ctx);
        assert!(!app.shell.center.picker_open());
        assert_eq!(app.ui.tabset(&ws).unwrap(), &before);
    });
    output.textures_delta.clear();
}

#[test]
fn keyboard_picker_selects_existing_tab_without_empty_pane() {
    let ctx = egui::Context::default();
    let mut app = App::offline(&ctx);
    let ws = workspace(&mut app);
    let tab = app.ui.ensure_tab(ws, TabKind::History);
    for events in [vec![], vec![key(Key::ArrowDown)], vec![key(Key::Enter)]] {
        let mut output = ctx.run_ui(input(events), |_| {
            center::prepare_panes(&mut app, &ctx);
            if !app.shell.center.picker_open() {
                perform(&mut app, Command::Split(Direction::Right));
            }
            split_picker::show(&mut app, &ctx);
        });
        output.textures_delta.clear();
    }
    let set = app.ui.tabset(&ws).unwrap();
    assert_eq!(set.pane_count(), 2);
    assert_eq!(set.focused_tab(), Some(tab));
    assert!(!app.shell.center.picker_open());
}

#[test]
fn new_cli_grid_matches_post_split_pane_and_header_in_both_orientations() {
    for direction in [Direction::Right, Direction::Down] {
        let ctx = egui::Context::default();
        let mut app = App::offline(&ctx);
        let ws = workspace(&mut app);
        let mut output = ctx.run_ui(input(vec![]), |_| {
            center::prepare_panes(&mut app, &ctx);
            let pane = app.ui.tabset(&ws).unwrap().focused_pane.unwrap();
            let target = Target::Split { pane, direction };
            let grid = target_grid(&app, ws, target).unwrap();
            let id = app.ui.ensure_tab(ws, TabKind::History);
            assert!(place_tab(&mut app, ws, id, target));
            let set = app.ui.tabset(&ws).unwrap();
            let (body, min) = dimensions(&app);
            let rect = set.geometry(body, min).pane(set.focused_pane.unwrap()).unwrap();
            assert_eq!(
                grid,
                crate::terminal::grid_for(&ctx, rect.size() - Vec2::new(0.0, HEADER + crate::theme::size::SESSION_BAR))
            );
            let full = crate::terminal::grid_for(&ctx, body.size());
            assert!(grid.0 < full.0 || grid.1 < full.1);
        });
        output.textures_delta.clear();
    }
}

#[test]
fn rejected_split_keeps_picker_closed_and_explains_minimum() {
    let ctx = egui::Context::default();
    let mut app = App::offline(&ctx);
    let ws = workspace(&mut app);
    app.shell.center.body = Rect::from_min_size(Pos2::ZERO, Vec2::new(500.0, 400.0));
    let before = app.ui.tabset(&ws).unwrap().clone();
    perform(&mut app, Command::Split(Direction::Right));
    assert!(!app.shell.center.picker_open());
    assert_eq!(app.ui.tabset(&ws).unwrap(), &before);
    assert_eq!(app.toasts.last().unwrap().text, TOO_SMALL);
}

#[test]
fn moving_an_existing_file_tab_reuses_its_pane_at_the_minimum_width() {
    let ctx = egui::Context::default();
    let mut app = App::offline(&ctx);
    let ws = workspace(&mut app);
    app.shell.center.body = Rect::from_min_size(Pos2::ZERO, Vec2::new(600.0, 500.0));
    let kind = TabKind::Doc { ws, path: "notes.md".into() };
    let original = app.ui.tabset(&ws).unwrap().focused_pane.unwrap();
    let target = Target::Split { pane: original, direction: Direction::Right };
    assert!(place_kind(&mut app, ws, kind.clone(), target));
    app.ui.tabset_mut(&ws).focused_pane = Some(original);
    assert!(target_rect(&app, ws, target).is_none(), "a third pane does not fit");
    assert!(place_kind(&mut app, ws, kind, target), "moving the existing pane still fits");
    assert_eq!(app.ui.tabset(&ws).unwrap().pane_count(), 2);
    assert_eq!(app.ui.tabset(&ws).unwrap().tabs.len(), 2);
}

#[test]
fn four_pane_snapshot_fixture_has_only_non_terminal_tabs_and_round_trips() {
    let ui: crate::state::UiState = serde_json::from_str(include_str!("fixtures/four-pane-ui.json")).unwrap();
    let set = ui.current_tabset().unwrap();
    assert_eq!(set.panes(), [(1, 1), (2, 2), (3, 3), (4, 4)]);
    assert!(set.tabs.iter().all(|tab| !matches!(tab.kind, TabKind::Terminal { .. })));
    let geometry = set.geometry(Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0)), Vec2::new(280.0, 240.0));
    assert_eq!(geometry.pane(1).unwrap().top(), geometry.pane(2).unwrap().top());
    assert_eq!(geometry.pane(3).unwrap().top(), geometry.pane(4).unwrap().top());
    assert!(geometry.pane(1).unwrap().bottom() < geometry.pane(3).unwrap().top());
    let back: crate::state::UiState = serde_json::from_value(serde_json::to_value(&ui).unwrap()).unwrap();
    assert_eq!(back.current_tabset(), ui.current_tabset());
}

#[test]
fn snapshot_ui_state_example_loads_three_panes_and_round_trips() {
    let ui: crate::state::UiState = serde_json::from_str(include_str!("fixtures/three-pane-ui.json")).unwrap();
    let set = ui.current_tabset().unwrap();
    assert_eq!(set.panes(), [(1, 1), (2, 2), (3, 3)]);
    assert_eq!(set.focused_tab(), Some(2));
    assert!(set.fits(Rect::from_min_size(Pos2::ZERO, Vec2::new(1100.0, 800.0)), Vec2::new(280.0, 240.0)));
    let back: crate::state::UiState = serde_json::from_value(serde_json::to_value(&ui).unwrap()).unwrap();
    assert_eq!(back.current_tabset(), ui.current_tabset());
}

#[test]
fn split_directions_and_presets_each_have_their_own_icon() {
    let mut glyphs: Vec<&str> = [Direction::Left, Direction::Right, Direction::Up, Direction::Down]
        .into_iter()
        .map(split_icon)
        .chain(Preset::ALL.into_iter().map(preset_icon))
        .chain([command_icon(Command::Equalize), command_icon(Command::CloseAll)])
        .collect();
    let count = glyphs.len();
    glyphs.sort_unstable();
    glyphs.dedup();
    assert_eq!(glyphs.len(), count, "menu icons must tell the split kinds apart");
}
