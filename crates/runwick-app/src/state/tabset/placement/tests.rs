use super::*;
use crate::state::TabKind;
use egui::{Pos2, pos2, vec2};

fn bounds() -> Rect {
    Rect::from_min_size(Pos2::ZERO, vec2(1800.0, 1200.0))
}

fn min() -> Vec2 {
    vec2(280.0, 240.0)
}

fn tabs(count: u64) -> TabSet {
    let mut set =
        TabSet { tabs: (1..=count).map(|id| Tab { id, kind: TabKind::Start }).collect(), ..Default::default() };
    set.select_tab(1);
    set
}

#[test]
fn drop_zones_cover_edges_center_corners_and_quarter_boundaries() {
    let rect = Rect::from_min_size(pos2(100.0, 200.0), vec2(800.0, 400.0));
    for (x, y, expected) in [
        (0.1, 0.5, DropZone::Edge(Direction::Left)),
        (0.9, 0.5, DropZone::Edge(Direction::Right)),
        (0.5, 0.1, DropZone::Edge(Direction::Up)),
        (0.5, 0.9, DropZone::Edge(Direction::Down)),
        (0.5, 0.5, DropZone::Center),
        (0.25, 0.5, DropZone::Edge(Direction::Left)),
        (0.75, 0.5, DropZone::Edge(Direction::Right)),
        (0.5, 0.25, DropZone::Edge(Direction::Up)),
        (0.5, 0.75, DropZone::Edge(Direction::Down)),
        (0.05, 0.1, DropZone::Edge(Direction::Left)),
        (0.1, 0.05, DropZone::Edge(Direction::Up)),
        (0.95, 0.1, DropZone::Edge(Direction::Right)),
        (0.9, 0.05, DropZone::Edge(Direction::Up)),
        (0.05, 0.9, DropZone::Edge(Direction::Left)),
        (0.1, 0.95, DropZone::Edge(Direction::Down)),
        (0.95, 0.9, DropZone::Edge(Direction::Right)),
        (0.9, 0.95, DropZone::Edge(Direction::Down)),
        (0.125, 0.125, DropZone::Edge(Direction::Left)),
    ] {
        assert_eq!(
            DropZone::at(rect, rect.min + vec2(x * rect.width(), y * rect.height())),
            Some(expected),
            "{x}, {y}"
        );
    }
    assert_eq!(DropZone::at(rect, pos2(99.0, 200.0)), None);
}

#[test]
fn tiny_drop_zones_are_finite_and_minimum_refusal_is_atomic() {
    assert_eq!(DropZone::at(Rect::NOTHING, Pos2::ZERO), None);
    assert_eq!(DropZone::at(Rect::from_min_size(Pos2::ZERO, Vec2::ZERO), Pos2::ZERO), None);
    let tiny = Rect::from_min_size(Pos2::ZERO, vec2(1.0, 1.0));
    assert_eq!(DropZone::at(tiny, tiny.center()), Some(DropZone::Center));
    assert_eq!(DropZone::at(tiny, pos2(0.1, 0.5)), Some(DropZone::Edge(Direction::Left)));
    assert_eq!(DropZone::at(tiny, pos2(f32::NAN, 0.0)), None);
    let set = tabs(2);
    let before = set.clone();
    for direction in [Direction::Left, Direction::Right, Direction::Up, Direction::Down] {
        let zone = DropZone::Edge(direction);
        assert!(!zone.fits(tiny, min()));
        let exact = match direction.axis() {
            Axis::Horizontal => vec2(561.0, 240.0),
            Axis::Vertical => vec2(280.0, 481.0),
        };
        let body = Rect::from_min_size(Pos2::ZERO, exact);
        assert!(zone.fits(body, min()));
        let next = set.dropped(DropSource::Tab(2), 1, zone, body, min()).unwrap();
        assert!(next.fits(body, min()));
        assert_eq!(next.geometry(body, min()).pane(next.focused_pane.unwrap()), Some(zone.preview(body)));
        let short = Rect::from_min_size(Pos2::ZERO, exact - vec2(1.0, 1.0));
        assert!(set.dropped(DropSource::Tab(2), 1, zone, short, min()).is_none());
        assert_eq!(set, before);
    }
}

fn four_panes() -> TabSet {
    let mut set = tabs(6);
    set.apply_preset(Preset::Grid, bounds(), min());
    set
}

#[test]
fn header_drag_moves_to_neighbor_and_other_subtree_preserving_identity_and_focus() {
    for target in [2, 3, 4] {
        for direction in [Direction::Left, Direction::Right, Direction::Up, Direction::Down] {
            let set = four_panes();
            let next = set.dropped(DropSource::Pane(1), target, DropZone::Edge(direction), bounds(), min()).unwrap();
            assert_eq!(next.pane_tab(1), Some(1));
            assert_eq!(next.focused_pane, Some(1));
            assert_eq!(next.tabs, set.tabs);
            assert_eq!(next.pane_count(), 4);
            let geometry = next.geometry(bounds(), min());
            let moved = geometry.pane(1).unwrap();
            let target_rect = geometry.pane(target).unwrap();
            match direction {
                Direction::Left => assert!(moved.right() <= target_rect.left()),
                Direction::Right => assert!(moved.left() >= target_rect.right()),
                Direction::Up => assert!(moved.bottom() <= target_rect.top()),
                Direction::Down => assert!(moved.top() >= target_rect.bottom()),
            }
        }
    }
}

#[test]
fn header_drag_reuses_space_freed_by_neighbor_at_minimum_size() {
    let mut set = tabs(2);
    let rect = Rect::from_min_size(Pos2::ZERO, vec2(561.0, 481.0));
    set.apply_preset(Preset::Columns2, rect, min());
    let next = set.dropped(DropSource::Pane(1), 2, DropZone::Edge(Direction::Right), rect, min()).unwrap();
    assert_eq!(next.panes(), [(2, 2), (1, 1)]);
    assert_eq!(next.focused_pane, Some(1));
    assert!(next.fits(rect, min()));
}

#[test]
fn header_and_strip_center_drops_swap_across_subtrees_and_self_drop_does_nothing() {
    for source in [DropSource::Pane(1), DropSource::Tab(1)] {
        let set = four_panes();
        for target in [2, 3, 4] {
            let next = set.dropped(source, target, DropZone::Center, bounds(), min()).unwrap();
            assert_eq!(next.pane_tab(1), Some(target));
            assert_eq!(next.pane_tab(target), Some(1));
            assert_eq!(next.focused_pane, Some(target));
            assert_eq!(next.tabs, set.tabs);
        }
        for zone in [
            DropZone::Center,
            DropZone::Edge(Direction::Left),
            DropZone::Edge(Direction::Right),
            DropZone::Edge(Direction::Up),
            DropZone::Edge(Direction::Down),
        ] {
            assert!(set.dropped(source, 1, zone, bounds(), min()).is_none());
        }
    }
}

#[test]
fn strip_drops_place_hidden_tabs_without_closing_tabs_or_duplicating_visible_tabs() {
    let set = four_panes();
    let next = set.dropped(DropSource::Tab(6), 3, DropZone::Center, bounds(), min()).unwrap();
    assert_eq!(next.pane_tab(3), Some(6));
    assert_eq!(next.pane_count(), 4);
    assert_eq!(next.tabs, set.tabs);
    let next = set.dropped(DropSource::Tab(6), 3, DropZone::Edge(Direction::Down), bounds(), min()).unwrap();
    assert_eq!(next.pane_count(), 5);
    assert_eq!(next.focused_tab(), Some(6));
    assert_eq!(next.tabs, set.tabs);
    assert!(set.dropped(DropSource::Pane(99), 1, DropZone::Center, bounds(), min()).is_none());
    assert!(set.dropped(DropSource::Tab(99), 1, DropZone::Center, bounds(), min()).is_none());
}

#[test]
fn presets_cover_one_two_three_four_and_six_tabs_with_equal_shares() {
    for preset in Preset::ALL {
        for count in [1, 2, 3, 4, 6] {
            let mut set = tabs(count);
            set.select_tab(count);
            set.zoomed = true;
            let before = set.clone();
            let result = set.apply_preset(preset, bounds(), min());
            if count == 1 {
                assert_eq!(result, PresetResult::TooFewTabs);
                assert_eq!(set, before);
                continue;
            }
            let n = (count as usize).min(preset.count());
            assert_eq!(result, PresetResult::Applied { panes: n, reduced: n < preset.count() });
            assert_eq!(set.pane_count(), n);
            assert_eq!(set.focused_tab(), Some(count));
            assert_eq!(set.focused_pane, before.focused_pane);
            assert_eq!(set.tabs, before.tabs);
            assert!(!set.zoomed);
            assert!(set.fits(bounds(), min()));
            fn equal(node: &Node) {
                if let Node::Split { children, shares, .. } = node {
                    assert!(shares.iter().all(|s| (*s - 1.0 / children.len() as f32).abs() < 0.0001));
                    children.iter().for_each(equal);
                }
            }
            equal(set.layout.as_ref().unwrap());
            let panes = set.geometry(bounds(), min()).panes;
            if preset == Preset::Rows2 {
                assert_eq!(panes[0].1.width(), bounds().width());
                assert!(panes[0].1.bottom() < panes[1].1.top());
            } else if preset == Preset::Grid && n >= 3 {
                assert_eq!(panes[0].1.top(), panes[1].1.top());
                assert!(panes[1].1.bottom() < panes[2].1.top());
                if n == 3 {
                    assert_eq!(panes[2].1.width(), bounds().width());
                } else {
                    assert_eq!(panes[2].1.top(), panes[3].1.top());
                }
            } else {
                assert!(panes.windows(2).all(|pair| pair[0].1.right() < pair[1].1.left()));
                assert!(panes.iter().all(|(_, r)| r.height() == bounds().height()));
            }
        }
    }
}

#[test]
fn preset_fill_order_is_focus_then_spatial_reading_order_then_strip() {
    let mut set = tabs(6);
    let right = set.split_tab(2, 1, Direction::Right, bounds(), min()).unwrap();
    set.split_tab(3, 1, Direction::Down, bounds(), min());
    let bottom_right = set.split_tab(4, right, Direction::Down, bounds(), min()).unwrap();
    assert_eq!(set.panes().iter().map(|(_, tab)| *tab).collect::<Vec<_>>(), [1, 3, 2, 4]);
    set.focused_pane = Some(bottom_right);
    set.apply_preset(Preset::Grid, bounds(), min());
    assert_eq!(set.panes().iter().map(|(_, tab)| *tab).collect::<Vec<_>>(), [4, 1, 2, 3]);
    assert_eq!(set.focused_pane, Some(bottom_right));
    let mut set = tabs(6);
    set.select_tab(5);
    set.split_tab(3, 1, Direction::Right, bounds(), min());
    set.reorder(6, 0);
    set.apply_preset(Preset::Grid, bounds(), min());
    assert_eq!(set.panes().iter().map(|(_, tab)| *tab).collect::<Vec<_>>(), [3, 5, 6, 1]);
}

#[test]
fn preset_refusal_preserves_layout_tabs_focus_zoom_and_next_id() {
    for preset in Preset::ALL {
        for count in [2, 3, 4, 6] {
            let mut set = tabs(count);
            set.zoomed = true;
            let before = set.clone();
            let too_small = Rect::from_min_size(Pos2::ZERO, min());
            assert_eq!(set.apply_preset(preset, too_small, min()), PresetResult::TooSmall);
            assert_eq!(set, before);
        }
    }
}

#[test]
fn preset_fill_uses_strip_order_for_tabs_hidden_by_zoom_or_narrow_fallback() {
    for (zoomed, body, preset) in [
        (true, bounds(), Preset::Columns2),
        (false, Rect::from_min_size(Pos2::ZERO, vec2(500.0, 1200.0)), Preset::Rows2),
    ] {
        let mut set = tabs(3);
        set.split_tab(3, 1, Direction::Right, bounds(), min());
        set.focused_pane = Some(1);
        set.zoomed = zoomed;
        assert!(zoomed || !set.fits(body, min()));
        assert_eq!(set.apply_preset(preset, body, min()), PresetResult::Applied { panes: 2, reduced: false });
        assert_eq!(set.panes().iter().map(|(_, tab)| *tab).collect::<Vec<_>>(), [1, 2]);
        assert_eq!(set.focused_pane, Some(1));
    }
}
