use crate::client::HostKey;
use crate::state::layout::PaneId;
use crate::state::{TabKind, TabSet};
use runwick_core::api::activity::Group;
use std::collections::HashMap;

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Attention {
    pub rings: Vec<PaneId>,
    pub hidden: Option<PaneId>,
}

impl Attention {
    pub fn decide(set: &TabSet, groups: &HashMap<(HostKey, uuid::Uuid), Group>, single: bool) -> Self {
        let mut result = Self::default();
        for (pane, tab) in set.panes() {
            let Some(TabKind::Terminal { host, session }) = set.tabs.iter().find(|t| t.id == tab).map(|t| &t.kind)
            else {
                continue;
            };
            if groups.get(&(*host, *session)).is_some_and(|group| group.needs_person()) {
                if single && set.focused_pane != Some(pane) {
                    result.hidden.get_or_insert(pane);
                } else {
                    result.rings.push(pane);
                }
            }
        }
        result
    }
}

#[cfg(test)]
mod tests;
