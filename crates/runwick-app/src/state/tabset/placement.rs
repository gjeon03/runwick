use super::*;
use crate::state::layout::{DropSource, DropZone, Preset, PresetResult};

impl TabSet {
    /// Build a complete candidate before changing anything. Preview and release use the same decision.
    pub fn dropped(&self, source: DropSource, target: PaneId, zone: DropZone, body: Rect, min: Vec2) -> Option<Self> {
        let tab = match source {
            DropSource::Tab(tab) => tab,
            DropSource::Pane(pane) => self.pane_tab(pane)?,
        };
        if !self.tabs.iter().any(|candidate| candidate.id == tab) || self.pane_tab(target)? == tab {
            return None;
        }
        let mut staged = self.clone();
        match zone {
            DropZone::Center => staged.drop_in_pane(tab, target),
            DropZone::Edge(direction) => {
                let existing = staged.panes().into_iter().find(|(_, id)| *id == tab).map(|(id, _)| id);
                if let Some(pane) = existing {
                    staged.layout = staged.layout.take()?.remove(pane);
                }
                // Removing a neighbor can free the space needed by this split.
                let target_rect = staged.geometry(body, min).pane(target)?;
                if !zone.fits(target_rect, min) {
                    return None;
                }
                let moved = existing.unwrap_or_else(|| staged.alloc_pane_id());
                if !staged.layout.as_mut()?.split(target, moved, tab, direction) {
                    return None;
                }
                staged.layout = staged.layout.take().and_then(Node::simplified);
                if !staged.fits(body, min) {
                    return None;
                }
                staged.focused_pane = Some(moved);
                staged.zoomed = false;
            }
        }
        Some(staged)
    }

    pub fn apply_preset(&mut self, preset: Preset, body: Rect, min: Vec2) -> PresetResult {
        if self.tabs.len() < 2 {
            return PresetResult::TooFewTabs;
        }
        let mut ordered = self.focused_tab().into_iter().collect::<Vec<_>>();
        let mut visible =
            if self.zoomed || !self.fits(body, min) { Vec::new() } else { self.geometry(body, min).panes };
        visible.sort_by(|a, b| a.1.top().total_cmp(&b.1.top()).then(a.1.left().total_cmp(&b.1.left())));
        for tab in visible.into_iter().filter_map(|(pane, _)| self.pane_tab(pane)).chain(self.tabs.iter().map(|t| t.id))
        {
            if !ordered.contains(&tab) {
                ordered.push(tab);
            }
        }
        ordered.truncate(preset.count());
        let count = ordered.len();
        let mut staged = self.clone();
        let existing = self.panes();
        let panes: Vec<_> = ordered
            .into_iter()
            .map(|tab| {
                let id = existing
                    .iter()
                    .find(|(_, id)| *id == tab)
                    .map(|(id, _)| *id)
                    .unwrap_or_else(|| staged.alloc_pane_id());
                Node::Pane { id, tab }
            })
            .collect();
        staged.focused_pane = Some(panes[0].panes()[0].0);
        staged.layout = Some(preset.tree(panes));
        staged.zoomed = false;
        if !staged.fits(body, min) {
            return PresetResult::TooSmall;
        }
        *self = staged;
        PresetResult::Applied { panes: count, reduced: count < preset.count() }
    }
}

#[cfg(test)]
mod tests;
