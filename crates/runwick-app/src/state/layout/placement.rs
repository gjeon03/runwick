use super::{Axis, DIVIDER_WIDTH, Direction, PaneId};
use crate::state::TabId;
use egui::{Pos2, Rect, Vec2};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropSource {
    Tab(TabId),
    Pane(PaneId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropZone {
    Center,
    Edge(Direction),
}

impl DropZone {
    /// Compare distances in fractions of the pane, so corners work at any aspect ratio.
    /// Exact ties prefer the horizontal edge; the quarter boundary belongs to the band.
    pub fn at(rect: Rect, pointer: Pos2) -> Option<Self> {
        if !rect.is_finite() || !rect.is_positive() || !pointer.is_finite() || !rect.contains(pointer) {
            return None;
        }
        let x = (pointer.x - rect.left()) / rect.width();
        let y = (pointer.y - rect.top()) / rect.height();
        let (distance, direction) =
            [(x, Direction::Left), (1.0 - x, Direction::Right), (y, Direction::Up), (1.0 - y, Direction::Down)]
                .into_iter()
                .min_by(|a, b| a.0.total_cmp(&b.0))?;
        Some(if distance <= 0.25 { Self::Edge(direction) } else { Self::Center })
    }

    pub fn preview(self, mut rect: Rect) -> Rect {
        match self {
            Self::Center => {}
            Self::Edge(Direction::Left) => rect.max.x = rect.center().x - DIVIDER_WIDTH / 2.0,
            Self::Edge(Direction::Right) => rect.min.x = rect.center().x + DIVIDER_WIDTH / 2.0,
            Self::Edge(Direction::Up) => rect.max.y = rect.center().y - DIVIDER_WIDTH / 2.0,
            Self::Edge(Direction::Down) => rect.min.y = rect.center().y + DIVIDER_WIDTH / 2.0,
        }
        rect
    }

    pub fn fits(self, rect: Rect, minimum: Vec2) -> bool {
        let size = self.preview(rect).size();
        size.x + 0.001 >= minimum.x && size.y + 0.001 >= minimum.y
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Center => "여기에 열기",
            Self::Edge(Direction::Left) => "왼쪽에 열기",
            Self::Edge(Direction::Right) => "오른쪽에 열기",
            Self::Edge(Direction::Up) => "위에 열기",
            Self::Edge(Direction::Down) => "아래에 열기",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preset {
    Columns2,
    Rows2,
    Columns3,
    Grid,
}

impl Preset {
    pub const ALL: [Self; 4] = [Self::Columns2, Self::Rows2, Self::Columns3, Self::Grid];

    pub fn label(self) -> &'static str {
        match self {
            Self::Columns2 => "좌우 2칸",
            Self::Rows2 => "위아래 2칸",
            Self::Columns3 => "3열",
            Self::Grid => "2×2",
        }
    }

    pub fn count(self) -> usize {
        match self {
            Self::Columns2 | Self::Rows2 => 2,
            Self::Columns3 => 3,
            Self::Grid => 4,
        }
    }

    pub(crate) fn tree(self, mut panes: Vec<super::Node>) -> super::Node {
        fn split(axis: Axis, children: Vec<super::Node>) -> super::Node {
            let shares = vec![1.0 / children.len() as f32; children.len()];
            super::Node::Split { axis, children, shares }
        }
        if self == Self::Grid && panes.len() > 2 {
            let bottom = panes.split_off(2);
            let bottom = if bottom.len() == 1 { bottom[0].clone() } else { split(Axis::Horizontal, bottom) };
            split(Axis::Vertical, vec![split(Axis::Horizontal, panes), bottom])
        } else {
            split(if self == Self::Rows2 { Axis::Vertical } else { Axis::Horizontal }, panes)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresetResult {
    Applied { panes: usize, reduced: bool },
    TooFewTabs,
    TooSmall,
}
