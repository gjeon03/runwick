use super::*;
use egui::{Pos2, vec2};

fn pane(id: u64) -> Node {
    Node::Pane { id, tab: id }
}

fn split(axis: Axis, children: Vec<Node>, shares: Vec<f32>) -> Node {
    Node::Split { axis, children, shares }
}

fn bounds() -> Rect {
    Rect::from_min_size(Pos2::ZERO, vec2(1202.0, 802.0))
}

#[test]
fn simplification_flattens_same_axis_preserving_relative_weights() {
    let tree = split(
        Axis::Horizontal,
        vec![pane(1), split(Axis::Horizontal, vec![pane(2), pane(3)], vec![1.0, 3.0])],
        vec![0.4, 0.6],
    )
    .simplified()
    .unwrap();
    let Node::Split { children, shares, .. } = &tree else { panic!("expected split") };
    assert_eq!(children, &[pane(1), pane(2), pane(3)]);
    for (actual, expected) in shares.iter().zip([0.4, 0.15, 0.45]) {
        assert!((actual - expected).abs() < 0.00001);
    }
    let geometry = tree.geometry(bounds(), vec2(80.0, 60.0));
    assert_eq!(geometry.panes.len(), 3);
    assert!((geometry.panes[0].1.width() - 480.0).abs() < 0.01);
    assert!((geometry.panes[1].1.width() - 180.0).abs() < 0.01);
    assert!((geometry.panes[2].1.width() - 540.0).abs() < 0.01);
}

#[test]
fn removing_leaves_collapses_singletons_and_repeated_axes() {
    let tree = split(
        Axis::Horizontal,
        vec![
            pane(1),
            split(
                Axis::Vertical,
                vec![pane(2), split(Axis::Horizontal, vec![pane(3), pane(4)], vec![1.0, 1.0])],
                vec![1.0, 1.0],
            ),
        ],
        vec![1.0, 1.0],
    );
    let tree = tree.remove(2).unwrap();
    let Node::Split { axis, children, shares } = &tree else { panic!("expected split") };
    assert_eq!(*axis, Axis::Horizontal);
    assert_eq!(children.len(), 3);
    assert_eq!(shares, &[0.5, 0.25, 0.25]);
    assert_eq!(tree.remove(3).unwrap().remove(4), Some(pane(1)));
    assert_eq!(pane(1).remove(1), None);
}

#[test]
fn nested_geometry_tiles_both_axes_and_emits_local_dividers() {
    let tree = split(
        Axis::Horizontal,
        vec![pane(1), split(Axis::Vertical, vec![pane(2), pane(3)], vec![1.0, 1.0])],
        vec![1.0, 1.0],
    );
    let geometry = tree.geometry(bounds(), vec2(100.0, 60.0));
    let left = geometry.pane(1).unwrap();
    let top = geometry.pane(2).unwrap();
    let bottom = geometry.pane(3).unwrap();
    assert_eq!(left.height(), bounds().height());
    assert_eq!(top.left(), left.right() + 1.0);
    assert_eq!(bottom.top(), top.bottom() + 1.0);
    assert_eq!(bottom.right(), bounds().right());
    assert_eq!(bottom.bottom(), bounds().bottom());
    let vertical = geometry.dividers.iter().find(|d| d.axis == Axis::Vertical).unwrap();
    assert_eq!(vertical.path, [1]);
    assert_eq!(vertical.rect.height(), 1.0);
    assert_eq!(vertical.handle().height(), 7.0);
    assert_eq!(vertical.rect.left(), top.left());
    let horizontal = geometry.dividers.iter().find(|d| d.axis == Axis::Horizontal).unwrap();
    assert_eq!(horizontal.path, Vec::<usize>::new());
    assert_eq!(horizontal.rect.width(), 1.0);
    assert_eq!(horizontal.handle().width(), 7.0);
}

#[test]
fn geometry_clamps_feasible_minimums_without_mutating_saved_shares() {
    let tree = split(Axis::Horizontal, vec![pane(1), pane(2), pane(3)], vec![0.01, 0.09, 0.9]);
    let original = tree.clone();
    let geometry = tree.geometry(Rect::from_min_size(Pos2::ZERO, vec2(602.0, 200.0)), vec2(150.0, 100.0));
    assert_eq!(tree, original);
    assert_eq!(geometry.panes.iter().map(|(_, rect)| rect.width()).collect::<Vec<_>>(), [150.0, 150.0, 300.0]);
    let small = tree.geometry(Rect::from_min_size(Pos2::ZERO, vec2(302.0, 200.0)), vec2(150.0, 100.0));
    assert_eq!(small.panes.len(), 3);
    assert!(small.panes.iter().all(|(_, rect)| rect.width() >= 0.0));
}

#[test]
fn uneven_geometric_neighbors_follow_overlap_instead_of_tree_order() {
    let tree = split(
        Axis::Horizontal,
        vec![
            split(Axis::Vertical, vec![pane(1), pane(2)], vec![1.0, 3.0]),
            split(Axis::Vertical, vec![pane(3), pane(4), pane(5)], vec![1.0, 1.0, 2.0]),
        ],
        vec![1.0, 1.0],
    );
    let geometry = tree.geometry(bounds(), vec2(100.0, 50.0));
    assert_eq!(geometry.neighbor(1, Direction::Right), Some(3));
    assert_eq!(geometry.neighbor(2, Direction::Right), Some(5));
    assert_eq!(geometry.neighbor(4, Direction::Left), Some(2));
    assert_eq!(geometry.neighbor(3, Direction::Down), Some(4));
    assert_eq!(geometry.neighbor(1, Direction::Left), None);
}

#[test]
fn recursive_minimum_includes_every_divider() {
    let tree = split(
        Axis::Horizontal,
        vec![pane(1), split(Axis::Vertical, vec![pane(2), pane(3)], vec![1.0, 1.0])],
        vec![1.0, 1.0],
    );
    assert_eq!(tree.minimum(vec2(200.0, 100.0)), vec2(401.0, 201.0));
}

#[test]
fn directional_navigation_does_not_jump_to_a_diagonal_pane() {
    let geometry = Geometry {
        panes: vec![
            (1, Rect::from_min_size(Pos2::ZERO, vec2(200.0, 200.0))),
            (2, Rect::from_min_size(egui::pos2(201.0, 201.0), vec2(200.0, 200.0))),
        ],
        dividers: Vec::new(),
    };
    assert_eq!(geometry.neighbor(1, Direction::Right), None);
    assert_eq!(geometry.neighbor(1, Direction::Down), None);
    assert_eq!(geometry.neighbor(2, Direction::Left), None);
    assert_eq!(geometry.neighbor(2, Direction::Up), None);
}

#[test]
fn extreme_and_invalid_weights_stay_finite_and_positive() {
    let shares = normalized_shares(&[f32::MAX, f32::MIN_POSITIVE, f32::NAN, -2.0], 5);
    assert_eq!(shares.len(), 5);
    assert!(shares.iter().all(|share| share.is_finite() && *share > 0.0));
    assert!((shares.iter().sum::<f32>() - 1.0).abs() < 0.001);
}
