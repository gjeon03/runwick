use super::*;
use crate::state::TabKind;
use egui::{Pos2, vec2};

fn bounds() -> Rect {
    Rect::from_min_size(Pos2::ZERO, vec2(1600.0, 1000.0))
}

fn minimum() -> Vec2 {
    vec2(200.0, 120.0)
}

fn tabs() -> TabSet {
    let mut set = TabSet { tabs: (1..=8).map(|id| Tab { id, kind: TabKind::Start }).collect(), ..Default::default() };
    set.select_tab(1);
    set
}

fn split_tabs() -> (TabSet, PaneId, PaneId) {
    let mut set = tabs();
    let a = set.focused_pane.unwrap();
    let b = set.split_tab(2, a, Direction::Right, bounds(), minimum()).unwrap();
    (set, a, b)
}

#[test]
fn four_direction_splits_keep_order_and_stable_pane_identity() {
    for direction in [Direction::Left, Direction::Right, Direction::Up, Direction::Down] {
        let mut set = tabs();
        let original = set.focused_pane.unwrap();
        let added = set.split_tab(2, original, direction, bounds(), minimum()).unwrap();
        assert_eq!(set.pane_tab(original), Some(1));
        assert_eq!(set.pane_tab(added), Some(2));
        let expected =
            if direction.before() { vec![(added, 2), (original, 1)] } else { vec![(original, 1), (added, 2)] };
        assert_eq!(set.panes(), expected);
        assert_eq!(set.focused_pane, Some(added));
        assert_eq!(set.tabs.iter().map(|tab| tab.id).collect::<Vec<_>>(), (1..=8).collect::<Vec<_>>());
    }
}

#[test]
fn arbitrary_nested_splits_and_same_axis_splits_have_no_fixed_count_limit() {
    let (mut set, a, b) = split_tabs();
    let c = set.split_tab(3, a, Direction::Down, bounds(), minimum()).unwrap();
    let d = set.split_tab(4, b, Direction::Down, bounds(), minimum()).unwrap();
    let e = set.split_tab(5, d, Direction::Down, bounds(), minimum()).unwrap();
    assert_eq!(set.panes(), [(a, 1), (c, 3), (b, 2), (d, 4), (e, 5)]);
    let Node::Split { children, .. } = set.layout.as_ref().unwrap() else { panic!("expected split") };
    let Node::Split { children, .. } = &children[1] else { panic!("expected nested split") };
    assert_eq!(children.len(), 3);
}

#[test]
fn selecting_visible_tabs_only_focuses_and_hidden_tabs_replace_focused_pane() {
    let (mut set, a, b) = split_tabs();
    set.select_tab(1);
    assert_eq!(set.focused_pane, Some(a));
    set.select_tab(3);
    assert_eq!(set.panes(), [(a, 3), (b, 2)]);
    set.select_tab(2);
    assert_eq!(set.focused_pane, Some(b));
    set.show_in_pane(3, b);
    assert_eq!(set.focused_pane, Some(a));
    assert_eq!(set.panes(), [(a, 3), (b, 2)]);
    set.select_tab(500);
    assert_eq!(set.focused_tab(), Some(3));
}

#[test]
fn number_shortcuts_use_the_focused_pane_and_nine_selects_the_last_tab() {
    let (mut set, a, b) = split_tabs();
    set.select_number(8);
    assert_eq!(set.panes(), [(a, 1), (b, 8)]);
    set.select_number(0);
    assert_eq!(set.focused_pane, Some(a));
    set.select_number(1);
    assert_eq!(set.panes(), [(a, 2), (b, 8)]);
    set.select_number(50);
    assert_eq!(set.focused_tab(), Some(2));
}

#[test]
fn dropping_a_visible_tab_swaps_contents_without_changing_panes_or_order() {
    let (mut set, a, b) = split_tabs();
    let order = set.tabs.clone();
    set.drop_in_pane(1, b);
    assert_eq!(set.panes(), [(a, 2), (b, 1)]);
    assert_eq!(set.focused_pane, Some(b));
    set.drop_in_pane(3, a);
    assert_eq!(set.panes(), [(a, 3), (b, 1)]);
    assert_eq!(set.tabs, order);
}

#[test]
fn moving_a_visible_tab_to_an_edge_removes_its_old_pane_without_duplicates() {
    let (mut set, a, b) = split_tabs();
    let c = set.split_tab(3, b, Direction::Down, bounds(), minimum()).unwrap();
    let moved = set.split_tab(2, a, Direction::Up, bounds(), minimum()).unwrap();
    assert_ne!(moved, b);
    assert_eq!(set.pane_tab(b), None);
    assert_eq!(set.panes(), [(moved, 2), (a, 1), (c, 3)]);
    assert_eq!(set.pane_count(), 3);
    assert_eq!(set.focused_pane, Some(moved));
}

#[test]
fn invalid_or_too_small_splits_are_atomic_and_preview_agrees() {
    let mut set = tabs();
    let pane = set.focused_pane.unwrap();
    let original = set.clone();
    let narrow = Rect::from_min_size(Pos2::ZERO, vec2(400.0, 1000.0));
    assert_eq!(set.preview_split(pane, Direction::Right, narrow, minimum()), None);
    assert_eq!(set.split_tab(2, pane, Direction::Right, narrow, minimum()), None);
    assert_eq!(set.split_tab(1, pane, Direction::Right, bounds(), minimum()), None);
    assert_eq!(set.split_tab(99, pane, Direction::Right, bounds(), minimum()), None);
    assert_eq!(set.split_tab(2, 99, Direction::Right, bounds(), minimum()), None);
    assert_eq!(set, original);
    let exact = Rect::from_min_size(Pos2::ZERO, vec2(401.0, 120.0));
    let preview = set.preview_split(pane, Direction::Right, exact, minimum()).unwrap();
    let added = set.split_tab(2, pane, Direction::Right, exact, minimum()).unwrap();
    assert_eq!(set.geometry(exact, minimum()).pane(added), Some(preview));
}

#[test]
fn nested_minimum_refusal_does_not_change_existing_layout() {
    let (mut set, a, _) = split_tabs();
    let original = set.clone();
    let short = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 240.0));
    assert_eq!(set.split_tab(3, a, Direction::Down, short, minimum()), None);
    assert_eq!(set, original);
}

#[test]
fn closing_any_pane_retains_tabs_and_single_pane_cannot_be_removed() {
    for index in 0..2 {
        let (mut set, a, b) = split_tabs();
        let order = set.tabs.clone();
        let pane = [a, b][index];
        set.close_pane(pane);
        assert_eq!(set.tabs, order);
        assert_eq!(set.pane_count(), 1);
        assert_eq!(set.focused_tab(), Some([2, 1][index]));
        let last = set.clone();
        set.close_pane(set.focused_pane.unwrap());
        assert_eq!(set, last);
    }
}

#[test]
fn closing_all_panes_keeps_the_focused_pane_and_all_tabs() {
    let (mut set, _, b) = split_tabs();
    let order = set.tabs.clone();
    set.zoomed = true;
    set.close_all_panes();
    assert_eq!(set.panes(), [(b, 2)]);
    assert_eq!(set.tabs, order);
    assert!(!set.zoomed);
}

#[test]
fn closing_visible_tabs_removes_panes_then_uses_previous_tab_fallback() {
    let (mut set, a, b) = split_tabs();
    set.close_tab(2);
    assert_eq!(set.panes(), [(a, 1)]);
    assert_eq!(set.pane_tab(b), None);
    set.select_tab(5);
    set.close_tab(5);
    assert_eq!(set.focused_tab(), Some(4));
    set.close_tab(8);
    assert_eq!(set.focused_tab(), Some(4));
    while let Some(tab) = set.tabs.first().map(|tab| tab.id) {
        set.close_tab(tab);
    }
    assert_eq!(set.layout, None);
    assert_eq!(set.focused_pane, None);
}

#[test]
fn reorder_preserves_layout_and_focus_and_keyboard_cycle_uses_pane_order() {
    let (mut set, a, b) = split_tabs();
    let c = set.split_tab(3, a, Direction::Down, bounds(), minimum()).unwrap();
    let layout = set.layout.clone();
    set.reorder(1, 8);
    assert_eq!(set.tabs.last().unwrap().id, 1);
    assert_eq!(set.layout, layout);
    assert_eq!(set.focused_pane, Some(c));
    set.focus_next(false);
    assert_eq!(set.focused_pane, Some(b));
    set.focus_next(false);
    assert_eq!(set.focused_pane, Some(a));
    set.focus_next(true);
    assert_eq!(set.focused_pane, Some(b));
}

#[test]
fn divider_resize_changes_only_adjacent_children_and_clamps_to_minimum() {
    let (mut set, a, _) = split_tabs();
    set.split_tab(3, a, Direction::Left, bounds(), minimum()).unwrap();
    set.equalize();
    let before = set.geometry(bounds(), minimum());
    let divider = before.dividers.iter().find(|divider| divider.index == 0).unwrap();
    set.resize_divider(divider, -10000.0, minimum());
    let after = set.geometry(bounds(), minimum());
    assert!((after.panes[0].1.width() - minimum().x).abs() < 0.01);
    assert!((after.panes[2].1.width() - before.panes[2].1.width()).abs() < 0.01);
    assert!((after.panes[2].1.left() - before.panes[2].1.left()).abs() < 0.01);
    let divider = after.dividers.iter().find(|divider| divider.index == 0).unwrap();
    set.resize_divider(divider, 10000.0, minimum());
    assert!((set.geometry(bounds(), minimum()).panes[1].1.width() - minimum().x).abs() < 0.01);
}

#[test]
fn keyboard_divider_resize_uses_nearest_ancestor_in_requested_direction() {
    let (mut set, a, b) = split_tabs();
    let c = set.split_tab(3, a, Direction::Down, bounds(), minimum()).unwrap();
    set.focused_pane = Some(c);
    let before = set.geometry(bounds(), minimum());
    set.move_divider(Direction::Right, bounds(), minimum(), 40.0);
    let wider = set.geometry(bounds(), minimum());
    assert!((wider.pane(c).unwrap().width() - before.pane(c).unwrap().width() - 40.0).abs() < 0.01);
    assert!((before.pane(b).unwrap().width() - wider.pane(b).unwrap().width() - 40.0).abs() < 0.01);
    set.move_divider(Direction::Up, bounds(), minimum(), 25.0);
    let taller = set.geometry(bounds(), minimum());
    assert!((taller.pane(c).unwrap().height() - wider.pane(c).unwrap().height() - 25.0).abs() < 0.01);
}

#[test]
fn equalize_one_split_does_not_change_nested_split_weights() {
    let (mut set, a, _) = split_tabs();
    set.split_tab(3, a, Direction::Down, bounds(), minimum()).unwrap();
    let geometry = set.geometry(bounds(), minimum());
    let inner = geometry.dividers.iter().find(|divider| !divider.path.is_empty()).unwrap();
    set.resize_divider(inner, 70.0, minimum());
    let before = set.geometry(bounds(), minimum());
    set.equalize_split(&[]);
    let after = set.geometry(bounds(), minimum());
    assert_eq!(before.panes[0].1.height(), after.panes[0].1.height());
    set.equalize();
    let equal = set.geometry(bounds(), minimum());
    assert!((equal.panes[0].1.height() - equal.panes[1].1.height()).abs() < 0.01);
}

#[test]
fn old_layout_fixture_migrates_ratio_focus_and_tab_order() {
    let set: TabSet = serde_json::from_str(
        r#"{
        "tabs":[{"id":7,"kind":"Start"},{"id":3,"kind":"History"},{"id":9,"kind":"Start"}],
        "active":7,"split":3,"focused_pane":"Right","split_ratio":0.63,"right_hidden":true
    }"#,
    )
    .unwrap();
    assert_eq!(set.panes(), [(1, 7), (2, 3)]);
    assert_eq!(set.focused_tab(), Some(3));
    assert_eq!(set.tabs.iter().map(|tab| tab.id).collect::<Vec<_>>(), [7, 3, 9]);
    let Node::Split { shares, .. } = set.layout.unwrap() else { panic!("expected split") };
    assert!((shares[0] - 0.63).abs() < 0.00001);
    assert!((shares[1] - 0.37).abs() < 0.00001);
}

#[test]
fn legacy_single_pane_and_missing_focus_fields_restore() {
    let single: TabSet = serde_json::from_str(r#"{"tabs":[{"id":4,"kind":"Start"}],"active":4}"#).unwrap();
    assert_eq!(single.focused_tab(), Some(4));
    let split: TabSet =
        serde_json::from_str(r#"{"tabs":[{"id":4,"kind":"Start"},{"id":5,"kind":"History"}],"active":4,"split":5}"#)
            .unwrap();
    assert_eq!(split.focused_tab(), Some(4));
    let Node::Split { shares, .. } = split.layout.unwrap() else { panic!("expected split") };
    assert_eq!(shares, [0.5, 0.5]);
}

#[test]
fn nested_round_trip_preserves_ids_order_shares_focus_but_not_zoom() {
    let (mut set, a, b) = split_tabs();
    set.split_tab(3, a, Direction::Down, bounds(), minimum()).unwrap();
    set.split_tab(4, b, Direction::Right, bounds(), minimum()).unwrap();
    let geometry = set.geometry(bounds(), minimum());
    set.resize_divider(&geometry.dividers[0], 25.0, minimum());
    set.reorder(1, 8);
    set.zoomed = true;
    let saved = serde_json::to_value(&set).unwrap();
    assert!(saved.get("active").is_none());
    assert!(saved.get("zoomed").is_none());
    let back: TabSet = serde_json::from_value(saved).unwrap();
    set.zoomed = false;
    assert_eq!(back, set);
}

#[test]
fn repair_prunes_unknown_tabs_and_duplicate_tabs_and_pane_ids() {
    let mut set = tabs();
    set.tabs.push(set.tabs[0].clone());
    set.layout = Some(Node::Split {
        axis: Axis::Horizontal,
        children: vec![
            Node::Pane { id: 10, tab: 1 },
            Node::Pane { id: 11, tab: 1 },
            Node::Pane { id: 10, tab: 2 },
            Node::Pane { id: 12, tab: 99 },
            Node::Pane { id: 13, tab: 3 },
        ],
        shares: vec![f32::NAN, -1.0, f32::INFINITY, 0.0, 0.5],
    });
    set.focused_pane = Some(12);
    set.repair();
    assert_eq!(set.panes(), [(10, 1), (13, 3)]);
    assert_eq!(set.tabs.len(), 8);
    assert_eq!(set.focused_pane, Some(10));
    assert!(set.next_pane_id > 13);
    let Node::Split { shares, .. } = set.layout.as_ref().unwrap() else { panic!("expected split") };
    assert!(shares.iter().all(|share| share.is_finite() && *share > 0.0));
    assert!((shares.iter().sum::<f32>() - 1.0).abs() < 0.00001);
}

#[test]
fn repair_creates_a_pane_for_open_tabs_and_clears_empty_focus() {
    let mut set = tabs();
    set.layout = None;
    set.focused_pane = Some(999);
    set.repair();
    assert_eq!(set.focused_tab(), Some(8));
    assert_eq!(set.pane_count(), 1);
    set.tabs.clear();
    set.zoomed = true;
    set.repair();
    assert_eq!(set.layout, None);
    assert_eq!(set.focused_pane, None);
    assert!(!set.zoomed);
}
