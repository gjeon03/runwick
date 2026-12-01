use super::{Axis, DIVIDER_WIDTH, Direction, Node, PaneId, normalized_shares};
use egui::{Rect, Vec2};

#[derive(Debug, Clone, PartialEq)]
pub struct Divider {
    pub path: Vec<usize>,
    pub index: usize,
    pub axis: Axis,
    pub rect: Rect,
    pub split_rect: Rect,
    pub sizes: Vec<f32>,
}

impl Divider {
    pub fn handle(&self) -> Rect {
        match self.axis {
            Axis::Horizontal => self.rect.expand2(Vec2::new(3.0, 0.0)),
            Axis::Vertical => self.rect.expand2(Vec2::new(0.0, 3.0)),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Geometry {
    pub panes: Vec<(PaneId, Rect)>,
    pub dividers: Vec<Divider>,
}

impl Geometry {
    pub fn pane(&self, pane: PaneId) -> Option<Rect> {
        self.panes.iter().find_map(|(id, rect)| (*id == pane).then_some(*rect))
    }

    pub fn neighbor(&self, pane: PaneId, direction: Direction) -> Option<PaneId> {
        let source = self.pane(pane)?;
        self.panes
            .iter()
            .filter(|(id, _)| *id != pane)
            .filter_map(|(id, candidate)| {
                let (advance, overlap, gap, offset) = match direction {
                    Direction::Right => (
                        candidate.center().x - source.center().x,
                        overlap(source.top(), source.bottom(), candidate.top(), candidate.bottom()),
                        (candidate.left() - source.right()).max(0.0),
                        (candidate.center().y - source.center().y).abs(),
                    ),
                    Direction::Left => (
                        source.center().x - candidate.center().x,
                        overlap(source.top(), source.bottom(), candidate.top(), candidate.bottom()),
                        (source.left() - candidate.right()).max(0.0),
                        (candidate.center().y - source.center().y).abs(),
                    ),
                    Direction::Down => (
                        candidate.center().y - source.center().y,
                        overlap(source.left(), source.right(), candidate.left(), candidate.right()),
                        (candidate.top() - source.bottom()).max(0.0),
                        (candidate.center().x - source.center().x).abs(),
                    ),
                    Direction::Up => (
                        source.center().y - candidate.center().y,
                        overlap(source.left(), source.right(), candidate.left(), candidate.right()),
                        (source.top() - candidate.bottom()).max(0.0),
                        (candidate.center().x - source.center().x).abs(),
                    ),
                };
                (advance > 0.01 && overlap > 0.0).then_some((*id, gap, offset, advance))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1).then(a.2.total_cmp(&b.2)).then(a.3.total_cmp(&b.3)).then(a.0.cmp(&b.0)))
            .map(|candidate| candidate.0)
    }
}

fn overlap(a0: f32, a1: f32, b0: f32, b1: f32) -> f32 {
    a1.min(b1) - a0.max(b0)
}

pub(super) fn calculate(node: &Node, rect: Rect, pane_min: Vec2) -> Geometry {
    let mut output = Geometry::default();
    visit(node, rect, pane_min, &mut Vec::new(), &mut output);
    output
}

fn visit(node: &Node, rect: Rect, pane_min: Vec2, path: &mut Vec<usize>, output: &mut Geometry) {
    match node {
        Node::Pane { id, .. } => output.panes.push((*id, rect)),
        Node::Split { axis, children, shares } => {
            let available =
                (axis.length(rect.size()) - DIVIDER_WIDTH * children.len().saturating_sub(1) as f32).max(0.0);
            let mins: Vec<_> = children.iter().map(|child| axis.length(child.minimum(pane_min))).collect();
            let sizes = allocate(available, &normalized_shares(shares, children.len()), &mins);
            let mut start = match axis {
                Axis::Horizontal => rect.left(),
                Axis::Vertical => rect.top(),
            };
            for (index, (child, size)) in children.iter().zip(&sizes).enumerate() {
                let mut child_rect = rect;
                match axis {
                    Axis::Horizontal => {
                        child_rect.min.x = start;
                        child_rect.max.x = start + size;
                    }
                    Axis::Vertical => {
                        child_rect.min.y = start;
                        child_rect.max.y = start + size;
                    }
                }
                path.push(index);
                visit(child, child_rect, pane_min, path, output);
                path.pop();
                start += size;
                if index + 1 < children.len() {
                    let mut divider = rect;
                    match axis {
                        Axis::Horizontal => {
                            divider.min.x = start;
                            divider.max.x = start + DIVIDER_WIDTH;
                        }
                        Axis::Vertical => {
                            divider.min.y = start;
                            divider.max.y = start + DIVIDER_WIDTH;
                        }
                    }
                    output.dividers.push(Divider {
                        path: path.clone(),
                        index,
                        axis: *axis,
                        rect: divider,
                        split_rect: rect,
                        sizes: sizes.clone(),
                    });
                    start += DIVIDER_WIDTH;
                }
            }
        }
    }
}

/// Preserve requested proportions except where a subtree needs its minimum allocation.
fn allocate(available: f32, shares: &[f32], mins: &[f32]) -> Vec<f32> {
    let mut sizes = vec![0.0; shares.len()];
    if mins.iter().sum::<f32>() > available {
        return shares.iter().map(|share| available * share).collect();
    }
    let mut remaining = available;
    let mut pending: Vec<_> = (0..shares.len()).collect();
    while !pending.is_empty() {
        let weight: f32 = pending.iter().map(|&i| shares[i]).sum();
        let clamped: Vec<_> = pending.iter().copied().filter(|&i| remaining * shares[i] / weight < mins[i]).collect();
        if clamped.is_empty() {
            for index in pending {
                sizes[index] = remaining * shares[index] / weight;
            }
            break;
        }
        for index in clamped {
            sizes[index] = mins[index];
            remaining -= mins[index];
            pending.retain(|&i| i != index);
        }
    }
    sizes
}
