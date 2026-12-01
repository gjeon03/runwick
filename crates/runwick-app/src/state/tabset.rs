use super::layout::{Axis, Direction, Divider, Geometry, Node, PaneId};
use super::{Tab, TabId};
use egui::{Rect, Vec2};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeSet;

mod placement;

/// Tabs and the independently persistent arrangement of visible panes in one workspace.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TabSet {
    pub tabs: Vec<Tab>,
    pub layout: Option<Node>,
    pub focused_pane: Option<PaneId>,
    #[serde(skip)]
    pub zoomed: bool,
    pub next_pane_id: PaneId,
}

impl Default for TabSet {
    fn default() -> Self {
        Self { tabs: Vec::new(), layout: None, focused_pane: None, zoomed: false, next_pane_id: 1 }
    }
}

impl<'de> Deserialize<'de> for TabSet {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum SavedFocus {
            Id(PaneId),
            Legacy(String),
        }

        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct Saved {
            tabs: Vec<Tab>,
            layout: Option<Node>,
            focused_pane: Option<SavedFocus>,
            next_pane_id: PaneId,
            active: Option<TabId>,
            split: Option<TabId>,
            split_ratio: Option<f32>,
        }

        let saved = Saved::deserialize(deserializer)?;
        let (layout, focused_pane) = if saved.layout.is_some() {
            (
                saved.layout,
                saved.focused_pane.and_then(|focus| match focus {
                    SavedFocus::Id(id) => Some(id),
                    SavedFocus::Legacy(_) => None,
                }),
            )
        } else if let Some(active) = saved.active {
            let first = Node::Pane { id: 1, tab: active };
            let ratio = saved.split_ratio.filter(|ratio| ratio.is_finite()).unwrap_or(0.5).clamp(0.1, 0.9);
            match saved.split {
                Some(split) if split != active => (
                    Some(Node::Split {
                        axis: Axis::Horizontal,
                        children: vec![first, Node::Pane { id: 2, tab: split }],
                        shares: vec![ratio, 1.0 - ratio],
                    }),
                    Some(if matches!(saved.focused_pane, Some(SavedFocus::Legacy(ref side)) if side == "Right") {
                        2
                    } else {
                        1
                    }),
                ),
                _ => (Some(first), Some(1)),
            }
        } else {
            (None, None)
        };
        let mut set =
            Self { tabs: saved.tabs, layout, focused_pane, zoomed: false, next_pane_id: saved.next_pane_id.max(1) };
        set.repair();
        Ok(set)
    }
}

impl TabSet {
    fn alloc_pane_id(&mut self) -> PaneId {
        let used: BTreeSet<_> = self.panes().into_iter().map(|(id, _)| id).collect();
        let mut candidate = self.next_pane_id.max(1);
        while used.contains(&candidate) {
            candidate = candidate.wrapping_add(1).max(1);
        }
        self.next_pane_id = candidate.wrapping_add(1).max(1);
        candidate
    }

    pub fn pane_tab(&self, pane: PaneId) -> Option<TabId> {
        self.layout.as_ref()?.pane_tab(pane)
    }

    pub fn focused_tab(&self) -> Option<TabId> {
        self.focused_pane.and_then(|pane| self.pane_tab(pane)).or_else(|| self.panes().first().map(|(_, tab)| *tab))
    }

    pub fn panes(&self) -> Vec<(PaneId, TabId)> {
        self.layout.as_ref().map(Node::panes).unwrap_or_default()
    }

    pub fn pane_count(&self) -> usize {
        self.panes().len()
    }

    pub fn select_tab(&mut self, id: TabId) {
        if !self.tabs.iter().any(|tab| tab.id == id) {
            return;
        }
        if let Some((pane, _)) = self.panes().into_iter().find(|(_, tab)| *tab == id) {
            self.focused_pane = Some(pane);
        } else if let Some(pane) = self.focused_pane.or_else(|| self.panes().first().map(|(pane, _)| *pane)) {
            self.show_in_pane(id, pane);
        } else {
            let pane = self.alloc_pane_id();
            self.layout = Some(Node::Pane { id: pane, tab: id });
            self.focused_pane = Some(pane);
        }
    }

    pub fn select_number(&mut self, number: usize) {
        let index = if number == 8 { self.tabs.len().checked_sub(1) } else { Some(number) };
        if let Some(id) = index.and_then(|i| self.tabs.get(i)).map(|tab| tab.id) {
            self.select_tab(id);
        }
    }

    /// A normal selection of an already visible tab focuses its existing pane.
    pub fn show_in_pane(&mut self, id: TabId, pane: PaneId) {
        if !self.tabs.iter().any(|tab| tab.id == id) {
            return;
        }
        if let Some((existing, _)) = self.panes().into_iter().find(|(_, tab)| *tab == id) {
            self.focused_pane = Some(existing);
        } else if let Some(layout) = self.layout.as_mut()
            && layout.set_tab(pane, id)
        {
            self.focused_pane = Some(pane);
        }
    }

    /// A drop onto the center exchanges visible tabs instead of duplicating them.
    pub fn drop_in_pane(&mut self, id: TabId, pane: PaneId) {
        let Some(old) = self.pane_tab(pane) else { return };
        if !self.tabs.iter().any(|tab| tab.id == id) {
            return;
        }
        let other = self.panes().into_iter().find(|(_, tab)| *tab == id).map(|(pane, _)| pane);
        if let Some(layout) = &mut self.layout {
            if let Some(other) = other {
                layout.set_tab(other, old);
            }
            layout.set_tab(pane, id);
        }
        self.focused_pane = Some(pane);
    }

    /// Closing a pane never closes its tab or its underlying run.
    pub fn close_pane(&mut self, pane: PaneId) {
        let panes = self.panes();
        let Some(index) = panes.iter().position(|(id, _)| *id == pane) else { return };
        if panes.len() <= 1 {
            return;
        }
        self.layout = self.layout.take().and_then(|layout| layout.remove(pane));
        if self.focused_pane == Some(pane) {
            let remaining = self.panes();
            self.focused_pane = remaining.get(index.min(remaining.len().saturating_sub(1))).map(|(id, _)| *id);
        }
        if self.pane_count() <= 1 {
            self.zoomed = false;
        }
    }

    pub fn close_all_panes(&mut self) {
        if let Some(pane) = self.focused_pane
            && let Some(tab) = self.pane_tab(pane)
        {
            self.layout = Some(Node::Pane { id: pane, tab });
        }
        self.zoomed = false;
        self.repair();
    }

    pub fn close_tab(&mut self, id: TabId) {
        let Some(index) = self.tabs.iter().position(|tab| tab.id == id) else { return };
        let pane = self.panes().into_iter().find(|(_, tab)| *tab == id).map(|(pane, _)| pane);
        if let Some(pane) = pane {
            if self.pane_count() > 1 {
                self.close_pane(pane);
            } else {
                self.tabs.remove(index);
                if let Some(fallback) = self.tabs.get(index.saturating_sub(1)).or(self.tabs.first()) {
                    self.layout.as_mut().unwrap().set_tab(pane, fallback.id);
                } else {
                    self.layout = None;
                    self.focused_pane = None;
                }
                self.repair();
                return;
            }
        }
        self.tabs.remove(index);
        self.repair();
    }

    pub fn reorder(&mut self, id: TabId, gap: usize) {
        let Some(from) = self.tabs.iter().position(|tab| tab.id == id) else { return };
        let gap = gap.min(self.tabs.len());
        let to = gap.saturating_sub(usize::from(from < gap));
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
    }

    pub fn repair(&mut self) {
        let mut ids = BTreeSet::new();
        self.tabs.retain(|tab| ids.insert(tab.id));
        self.layout =
            self.layout.take().and_then(|layout| layout.repaired(&ids, &mut BTreeSet::new(), &mut BTreeSet::new()));
        if self.layout.is_none()
            && let Some(tab) = self.tabs.last().map(|tab| tab.id)
        {
            let pane = self.alloc_pane_id();
            self.layout = Some(Node::Pane { id: pane, tab });
        }
        let panes = self.panes();
        if self.focused_pane.is_none_or(|focus| !panes.iter().any(|(pane, _)| *pane == focus)) {
            self.focused_pane = panes.first().map(|(id, _)| *id);
        }
        if let Some(max) = panes.iter().map(|(id, _)| *id).max()
            && let Some(next) = max.checked_add(1)
        {
            self.next_pane_id = self.next_pane_id.max(next);
        }
        self.next_pane_id = self.next_pane_id.max(1);
        if panes.len() <= 1 {
            self.zoomed = false;
        }
    }

    pub fn geometry(&self, rect: Rect, min: Vec2) -> Geometry {
        self.layout.as_ref().map(|layout| layout.geometry(rect, min)).unwrap_or_default()
    }

    pub fn fits(&self, rect: Rect, min: Vec2) -> bool {
        self.layout.as_ref().is_none_or(|layout| {
            let required = layout.minimum(min);
            required.x <= rect.width() + 0.001 && required.y <= rect.height() + 0.001
        })
    }

    pub fn preview_split(&self, pane: PaneId, direction: Direction, rect: Rect, min: Vec2) -> Option<Rect> {
        let mut staged = self.clone();
        let added = staged.alloc_pane_id();
        let layout = staged.layout.as_mut()?;
        if !layout.split(pane, added, 0, direction) {
            return None;
        }
        staged.layout = staged.layout.take().and_then(Node::simplified);
        staged.fits(rect, min).then(|| staged.geometry(rect, min).pane(added)).flatten()
    }

    /// Stage the entire move so a refused split changes neither tabs nor the layout.
    pub fn split_tab(
        &mut self,
        tab: TabId,
        pane: PaneId,
        direction: Direction,
        rect: Rect,
        min: Vec2,
    ) -> Option<PaneId> {
        if !self.tabs.iter().any(|candidate| candidate.id == tab) || self.pane_tab(pane).is_none_or(|old| old == tab) {
            return None;
        }
        let mut staged = self.clone();
        if let Some((old, _)) = staged.panes().into_iter().find(|(_, visible)| *visible == tab) {
            staged.layout = staged.layout.take().and_then(|layout| layout.remove(old));
        }
        let added = staged.alloc_pane_id();
        if !staged.layout.as_mut()?.split(pane, added, tab, direction) {
            return None;
        }
        staged.layout = staged.layout.take().and_then(Node::simplified);
        if !staged.fits(rect, min) {
            return None;
        }
        staged.focused_pane = Some(added);
        staged.zoomed = false;
        *self = staged;
        Some(added)
    }

    pub fn equalize(&mut self) {
        if let Some(layout) = &mut self.layout {
            layout.equalize();
        }
    }

    pub fn equalize_split(&mut self, path: &[usize]) {
        if let Some(Node::Split { children, shares, .. }) =
            self.layout.as_mut().and_then(|layout| layout.at_path_mut(path))
        {
            *shares = vec![1.0 / children.len().max(1) as f32; children.len()];
        }
    }

    pub fn focus_next(&mut self, reverse: bool) {
        let panes = self.panes();
        if panes.is_empty() {
            return;
        }
        let current = panes.iter().position(|(pane, _)| Some(*pane) == self.focused_pane).unwrap_or(0);
        let next = if reverse { (current + panes.len() - 1) % panes.len() } else { (current + 1) % panes.len() };
        self.focused_pane = Some(panes[next].0);
    }

    pub fn focus_neighbor(&mut self, direction: Direction, rect: Rect, min: Vec2) {
        if let Some(pane) = self.focused_pane
            && let Some(neighbor) = self.geometry(rect, min).neighbor(pane, direction)
        {
            self.focused_pane = Some(neighbor);
        }
    }

    pub fn resize_divider(&mut self, divider: &Divider, delta: f32, min: Vec2) {
        if !delta.is_finite() || delta == 0.0 {
            return;
        }
        let Some(Node::Split { axis, children, shares }) =
            self.layout.as_mut().and_then(|node| node.at_path_mut(&divider.path))
        else {
            return;
        };
        let index = divider.index;
        if *axis != divider.axis || index + 1 >= children.len() || divider.sizes.len() != children.len() {
            return;
        }
        let total = divider.sizes[index] + divider.sizes[index + 1];
        let first_min = axis.length(children[index].minimum(min));
        let second_min = axis.length(children[index + 1].minimum(min));
        if total < first_min + second_min {
            return;
        }
        let first = (divider.sizes[index] + delta).clamp(first_min, total - second_min);
        let mut sizes = divider.sizes.clone();
        sizes[index] = first;
        sizes[index + 1] = total - first;
        *shares = super::layout::normalized_shares(&sizes, sizes.len());
    }

    pub fn move_divider(&mut self, direction: Direction, rect: Rect, min: Vec2, step: f32) {
        let Some(pane) = self.focused_pane else { return };
        let Some(path) = self.layout.as_ref().and_then(|layout| layout.pane_path(pane)) else { return };
        let geometry = self.geometry(rect, min);
        for depth in (0..path.len()).rev() {
            let child = path[depth];
            let index = if direction.before() {
                let Some(index) = child.checked_sub(1) else { continue };
                index
            } else {
                child
            };
            if let Some(divider) = geometry.dividers.iter().find(|divider| {
                divider.path == path[..depth] && divider.index == index && divider.axis == direction.axis()
            }) {
                self.resize_divider(divider, if direction.before() { -step.abs() } else { step.abs() }, min);
                return;
            }
        }
    }
}

#[cfg(test)]
#[path = "tabset_tests.rs"]
mod tests;
