//! A persistent, context-free split tree. Coordinates are logical points.

mod geometry;
mod placement;

pub use geometry::{Divider, Geometry};
pub use placement::{DropSource, DropZone, Preset, PresetResult};

use super::TabId;
use egui::{Rect, Vec2};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub type PaneId = u64;
pub const DIVIDER_WIDTH: f32 = 1.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Axis {
    Horizontal,
    Vertical,
}

impl Axis {
    pub fn length(self, size: Vec2) -> f32 {
        match self {
            Self::Horizontal => size.x,
            Self::Vertical => size.y,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

impl Direction {
    pub fn axis(self) -> Axis {
        match self {
            Self::Left | Self::Right => Axis::Horizontal,
            Self::Up | Self::Down => Axis::Vertical,
        }
    }

    pub fn before(self) -> bool {
        matches!(self, Self::Left | Self::Up)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Node {
    Pane { id: PaneId, tab: TabId },
    Split { axis: Axis, children: Vec<Node>, shares: Vec<f32> },
}

impl Node {
    pub fn panes(&self) -> Vec<(PaneId, TabId)> {
        let mut panes = Vec::new();
        self.collect_panes(&mut panes);
        panes
    }

    fn collect_panes(&self, panes: &mut Vec<(PaneId, TabId)>) {
        match self {
            Self::Pane { id, tab } => panes.push((*id, *tab)),
            Self::Split { children, .. } => {
                for child in children {
                    child.collect_panes(panes);
                }
            }
        }
    }

    pub fn pane_tab(&self, pane: PaneId) -> Option<TabId> {
        match self {
            Self::Pane { id, tab } => (*id == pane).then_some(*tab),
            Self::Split { children, .. } => children.iter().find_map(|child| child.pane_tab(pane)),
        }
    }

    pub fn set_tab(&mut self, pane: PaneId, tab: TabId) -> bool {
        match self {
            Self::Pane { id, tab: current } if *id == pane => {
                *current = tab;
                true
            }
            Self::Pane { .. } => false,
            Self::Split { children, .. } => children.iter_mut().any(|child| child.set_tab(pane, tab)),
        }
    }

    pub fn minimum(&self, pane_min: Vec2) -> Vec2 {
        match self {
            Self::Pane { .. } => pane_min,
            Self::Split { axis, children, .. } => {
                let gap = DIVIDER_WIDTH * children.len().saturating_sub(1) as f32;
                children.iter().fold(
                    match axis {
                        Axis::Horizontal => Vec2::new(gap, 0.0),
                        Axis::Vertical => Vec2::new(0.0, gap),
                    },
                    |size, child| {
                        let min = child.minimum(pane_min);
                        match axis {
                            Axis::Horizontal => Vec2::new(size.x + min.x, size.y.max(min.y)),
                            Axis::Vertical => Vec2::new(size.x.max(min.x), size.y + min.y),
                        }
                    },
                )
            }
        }
    }

    pub fn geometry(&self, rect: Rect, pane_min: Vec2) -> Geometry {
        geometry::calculate(self, rect, pane_min)
    }

    pub fn split(&mut self, pane: PaneId, new_pane: PaneId, tab: TabId, direction: Direction) -> bool {
        match self {
            Self::Pane { id, .. } if *id == pane => {
                let old = self.clone();
                let new = Self::Pane { id: new_pane, tab };
                *self = Self::Split {
                    axis: direction.axis(),
                    children: if direction.before() { vec![new, old] } else { vec![old, new] },
                    shares: vec![0.5, 0.5],
                };
                true
            }
            Self::Pane { .. } => false,
            Self::Split { children, .. } => {
                children.iter_mut().any(|child| child.split(pane, new_pane, tab, direction))
            }
        }
    }

    pub fn remove(self, pane: PaneId) -> Option<Self> {
        match self {
            Self::Pane { id, .. } if id == pane => None,
            Self::Pane { .. } => Some(self),
            Self::Split { axis, children, shares } => {
                let shares = normalized_shares(&shares, children.len());
                let (children, shares) = children
                    .into_iter()
                    .zip(shares)
                    .filter_map(|(child, share)| child.remove(pane).map(|child| (child, share)))
                    .unzip();
                Self::Split { axis, children, shares }.simplified()
            }
        }
    }

    /// Flattening multiplies child shares by their former parent's allocation.
    pub fn simplified(self) -> Option<Self> {
        let Self::Split { axis, children, shares } = self else { return Some(self) };
        let weights = normalized_shares(&shares, children.len());
        let mut output = Vec::new();
        let mut output_shares = Vec::new();
        for (child, share) in children.into_iter().zip(weights) {
            match child.simplified() {
                Some(Self::Split { axis: child_axis, children, shares }) if child_axis == axis => {
                    output_shares.extend(shares.into_iter().map(|inner| share * inner));
                    output.extend(children);
                }
                Some(child) => {
                    output.push(child);
                    output_shares.push(share);
                }
                None => {}
            }
        }
        match output.len() {
            0 => None,
            1 => output.pop(),
            count => Some(Self::Split { axis, children: output, shares: normalized_shares(&output_shares, count) }),
        }
    }

    pub fn repaired(
        self,
        tabs: &BTreeSet<TabId>,
        seen_tabs: &mut BTreeSet<TabId>,
        seen_panes: &mut BTreeSet<PaneId>,
    ) -> Option<Self> {
        match self {
            Self::Pane { id, tab } => {
                if !tabs.contains(&tab) || seen_tabs.contains(&tab) || seen_panes.contains(&id) {
                    return None;
                }
                seen_tabs.insert(tab);
                seen_panes.insert(id);
                Some(self)
            }
            Self::Split { axis, children, shares } => {
                let shares = normalized_shares(&shares, children.len());
                let (children, shares) = children
                    .into_iter()
                    .zip(shares)
                    .filter_map(|(child, share)| {
                        child.repaired(tabs, seen_tabs, seen_panes).map(|child| (child, share))
                    })
                    .unzip();
                Self::Split { axis, children, shares }.simplified()
            }
        }
    }

    pub fn at_path_mut(&mut self, path: &[usize]) -> Option<&mut Self> {
        let Some((&first, rest)) = path.split_first() else { return Some(self) };
        let Self::Split { children, .. } = self else { return None };
        children.get_mut(first)?.at_path_mut(rest)
    }

    pub fn equalize(&mut self) {
        if let Self::Split { children, shares, .. } = self {
            *shares = vec![1.0 / children.len().max(1) as f32; children.len()];
            for child in children {
                child.equalize();
            }
        }
    }

    pub fn pane_path(&self, pane: PaneId) -> Option<Vec<usize>> {
        match self {
            Self::Pane { id, .. } => (*id == pane).then(Vec::new),
            Self::Split { children, .. } => children.iter().enumerate().find_map(|(i, child)| {
                let mut path = child.pane_path(pane)?;
                path.insert(0, i);
                Some(path)
            }),
        }
    }
}

pub(super) fn normalized_shares(shares: &[f32], count: usize) -> Vec<f32> {
    let valid: Vec<f64> = (0..count)
        .map(|i| shares.get(i).copied().filter(|v| v.is_finite() && *v > 0.0).unwrap_or(1.0) as f64)
        .collect();
    let sum: f64 = valid.iter().sum();
    valid.into_iter().map(|value| ((value / sum) as f32).max(f32::MIN_POSITIVE)).collect()
}

#[cfg(test)]
mod tests;
