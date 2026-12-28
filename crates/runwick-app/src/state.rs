//! UI state shared by the shell and feature views. Feature-specific state lives in each
//! feature's own `State` (see [`Features`]); keep this file to cross-cutting structure.

use crate::client::HostKey;
use runwick_core::api::projects::{ProjectId, WorkspaceId};
use runwick_core::api::sessions::SessionId;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

pub type TabId = u64;

/// A workspace as seen by the GUI: which host runs it and its id on that host.
/// For a remote workspace this is the device and the workspace id inside that device's host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct WsKey {
    pub host: HostKey,
    pub id: WorkspaceId,
}

impl WsKey {
    /// 모아 보기: the key of the tab set that belongs to no workspace. Never sent to a host.
    pub const GATHER: Self = Self { host: HostKey::Local, id: Uuid::max() };
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum TabKind {
    /// A CLI session (Claude, Codex, shell) running on `host`.
    Terminal {
        host: HostKey,
        session: SessionId,
    },
    /// A file in a workspace (edit Markdown/text, view code).
    Doc {
        ws: WsKey,
        path: String,
    },
    /// Timeline for one project or all projects.
    Timeline {
        project: Option<ProjectId>,
    },
    /// Conversation search expanded to the center.
    History,
    /// A specific record, independent of panel navigation.
    Record {
        host: HostKey,
        anchor: runwick_core::api::records::Anchor,
    },
    Pin {
        host: HostKey,
        id: Uuid,
    },
    /// Result of delegated work (S11).
    Result {
        host: HostKey,
        request: Uuid,
    },
    /// Merge/integration of a separated workspace (S11 merge).
    Merge {
        ws: WsKey,
    },
    Note {
        id: Uuid,
    },
    /// Start screen inside a workspace (pick a CLI or open files).
    Start,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tab {
    pub id: TabId,
    pub kind: TabKind,
}

pub mod layout;
mod tabset;
use layout::PaneId;
pub use tabset::TabSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SidebarMode {
    #[default]
    Sessions,
    Files,
    Notes,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ProjectFilter {
    #[default]
    All,
    Favorites,
}

/// Fixed tabs of the shared side panel. `Memo` and `Assistant` are global: they stay open across
/// workspaces and do not follow the focused session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum RightPanel {
    #[default]
    Activity,
    History,
    Pins,
    Workers,
    Memo,
    Assistant,
}

impl RightPanel {
    pub const ALL: [(Self, &'static str); 6] = [
        (Self::Activity, "활동"),
        (Self::History, "기록"),
        (Self::Pins, "핀"),
        (Self::Workers, "작업자"),
        (Self::Memo, "메모"),
        (Self::Assistant, "비서"),
    ];

    fn is_global(self) -> bool {
        matches!(self, Self::Memo | Self::Assistant)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PanelTarget {
    pub host: HostKey,
    pub session: SessionId,
}

/// What the drawer shows of a worker besides its result ([`PanelDetail::Result`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerFace {
    Talk,
    Screen,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PanelDetail {
    Message(crate::views::history::Opened),
    Pin {
        host: HostKey,
        id: Uuid,
    },
    Result {
        host: HostKey,
        request: Uuid,
    },
    /// A worker in the drawer; without a face the drawer picks one once it knows the work.
    Worker {
        host: HostKey,
        session: SessionId,
        face: Option<WorkerFace>,
    },
    WorkerList {
        host: HostKey,
        session: SessionId,
    },
    Space {
        ws: WsKey,
    },
}

impl PanelDetail {
    /// Shown in the worker drawer.
    pub fn is_worker(&self) -> bool {
        matches!(self, Self::Worker { .. } | Self::Result { .. })
    }
}

#[derive(Debug, Clone)]
pub struct PanelFrame {
    pub detail: PanelDetail,
    pub target: Option<PanelTarget>,
    return_tab: RightPanel,
    return_target: Option<PanelTarget>,
}

/// Selection and width persist per workspace; navigation is kept only for this window.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PanelState {
    pub selected: RightPanel,
    pub width: f32,
    #[serde(skip)]
    pub target: Option<PanelTarget>,
    #[serde(skip)]
    pub pinned: bool,
    #[serde(skip)]
    followed: Option<PanelTarget>,
    #[serde(skip)]
    pub stacks: BTreeMap<RightPanel, Vec<PanelFrame>>,
}

impl Default for PanelState {
    fn default() -> Self {
        Self {
            selected: RightPanel::Activity,
            width: crate::theme::size::RIGHT_PANEL,
            target: None,
            pinned: false,
            followed: None,
            stacks: BTreeMap::new(),
        }
    }
}

impl PanelState {
    pub fn follow(&mut self, target: Option<PanelTarget>) {
        if self.followed != target {
            self.followed = target;
            if !self.pinned
                && let Some(target) = target
            {
                self.target = Some(target);
                self.stacks.clear();
            }
        }
    }

    pub fn current(&self) -> Option<&PanelFrame> {
        self.stacks.get(&self.selected).and_then(|s| s.last())
    }

    pub fn current_target(&self) -> Option<PanelTarget> {
        match self.current() {
            Some(PanelFrame { detail: PanelDetail::Space { .. }, .. }) | None => self.target,
            Some(frame) => frame.target,
        }
    }

    pub fn pin(&mut self, pinned: bool) {
        self.target = if pinned { self.current_target() } else { self.followed };
        self.pinned = pinned;
        if !pinned {
            self.stacks.clear();
        }
    }

    pub fn push(&mut self, tab: RightPanel, detail: PanelDetail, target: Option<PanelTarget>) {
        if self.selected == tab && self.current().is_some_and(|f| f.detail == detail) {
            return;
        }
        let frame = PanelFrame { detail, target, return_tab: self.selected, return_target: self.target };
        self.stacks.entry(tab).or_default().push(frame);
        self.selected = tab;
    }

    pub fn back(&mut self) {
        if let Some(frame) = self.stacks.entry(self.selected).or_default().pop() {
            self.selected = frame.return_tab;
            self.target = frame.return_target;
        }
    }
}

// Older layouts stored a detail in the panel slot. Restore its fixed tab, leaving the
// transient detail stack empty, without discarding the rest of the saved layout.
fn deserialize_right<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Option<RightPanel>, D::Error> {
    let value = Option::<serde_json::Value>::deserialize(de)?;
    Ok(value.and_then(|v| {
        let name = v.as_str().or_else(|| v.as_object()?.keys().next().map(String::as_str))?;
        match name {
            "Activity" | "Space" => Some(RightPanel::Activity),
            "History" => Some(RightPanel::History),
            "Pins" => Some(RightPanel::Pins),
            "Memo" => Some(RightPanel::Memo),
            "Assistant" => Some(RightPanel::Assistant),
            "Workers" | "Collab" | "Result" => Some(RightPanel::Workers),
            _ => None,
        }
    }))
}

/// Top-level page in the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Page {
    /// Sidebar + tabs + center.
    #[default]
    Work,
    /// First start / no project (S00).
    Welcome,
    /// Settings (S13, S14).
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SettingsSection {
    #[default]
    General,
    Tools,
    Env,
    Mcp,
    Collab,
    Roles,
    Devices,
    Backup,
}

/// Modal flows. Each is drawn by the owning feature module.
#[derive(Debug, Clone, PartialEq)]
pub enum Modal {
    /// Pick a CLI for a new session in a workspace (S01).
    NewSession { ws: WsKey },
    /// Separate work into a worktree (S10).
    SplitWork { ws: WsKey },
    /// Session refresh (S12).
    Refresh { host: HostKey, session: SessionId },
    /// File opened above a worker conversation or without a center workspace.
    FilePreview { ws: WsKey, path: String },
    /// Stop everything and quit.
    Quit,
    /// The local recovery list, or a specific session selected on another host.
    Resume(Option<PanelTarget>),
    /// The window and this computer's host run different builds (views/update.rs).
    Update,
    /// Add a device (S13 devices).
    AddDevice,
    /// Make a new folder and add it as a project.
    NewProject,
    /// Choose sessions for 모아 보기.
    Gather,
    /// Continue a conversation from an ordinary terminal.
    Import,
    /// Rename something inline-confirmed.
    Rename { target: RenameTarget },
}

#[derive(Debug, Clone, PartialEq)]
pub enum RenameTarget {
    Project { host: HostKey, id: ProjectId },
    Workspace(WsKey),
    Session { host: HostKey, id: SessionId },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Success,
    Error,
}

#[derive(Debug, Clone)]
pub struct Toast {
    pub kind: ToastKind,
    pub text: String,
    pub created: std::time::Instant,
}

/// Cross-cutting UI state, persisted per computer as the layout.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiState {
    pub page: Page,
    pub selected_project: Option<ProjectId>,
    pub selected_ws: Option<WsKey>,
    /// The center shows 모아 보기. `selected_ws` is then the workspace of its focused pane.
    #[serde(default)]
    pub gathering: bool,
    pub sidebar_mode: SidebarMode,
    pub project_filter: ProjectFilter,
    #[serde(skip)]
    pub project_search: String,
    pub expanded_projects: BTreeSet<ProjectId>,
    /// Ended sessions are collapsed until explicitly expanded in this workspace.
    #[serde(default)]
    pub expanded_ended_sessions: BTreeSet<WsKey>,
    /// Default view of agent sessions and sessions where the person chose the other view.
    #[serde(default)]
    pub conversation_default: bool,
    #[serde(default)]
    pub alternate_session_views: BTreeSet<(HostKey, SessionId)>,
    /// The pane and tab from which a conversation file preview was opened in this window.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    preview_returns: BTreeMap<TabId, (PaneId, TabId)>,
    pub tabsets: BTreeMap<String, TabSet>,
    #[serde(default, deserialize_with = "deserialize_right")]
    pub right: Option<RightPanel>,
    #[serde(default)]
    pub panels: BTreeMap<String, PanelState>,
    #[serde(skip)]
    panel_workspace: Option<String>,
    #[serde(skip)]
    panel_lock: Option<PanelTarget>,
    pub sidebar_width: f32,
    pub right_width: f32,
    /// The panel's width while it shows the assistant; the other tabs keep `right_width`.
    #[serde(default = "default_assistant_width")]
    pub assistant_width: f32,
    /// The panel's width while it shows a worker.
    #[serde(default = "default_worker_width")]
    pub worker_width: f32,
    /// The assistant conversation the tab shows; `None` shows this computer's newest.
    #[serde(default)]
    pub assistant_session: Option<SessionId>,
    pub sidebar_collapsed: bool,
    pub settings_section: SettingsSection,
    /// Filter the sidebar to one device (only shown when devices are registered).
    #[serde(default)]
    pub device_filter: Option<HostKey>,
    /// Interrupted sessions the resume choice was already shown for: it does not open by itself
    /// again for them (전체 활동 keeps offering 재개 선택).
    #[serde(default)]
    pub resume_seen: BTreeSet<SessionId>,
    #[serde(skip)]
    pub palette_open: bool,
    #[serde(skip)]
    pub modal: Option<Modal>,
    #[serde(skip)]
    pub next_tab_id: TabId,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            page: Page::Work,
            selected_project: None,
            selected_ws: None,
            gathering: false,
            sidebar_mode: SidebarMode::Sessions,
            project_filter: ProjectFilter::All,
            project_search: String::new(),
            expanded_projects: BTreeSet::new(),
            expanded_ended_sessions: BTreeSet::new(),
            conversation_default: false,
            alternate_session_views: BTreeSet::new(),
            preview_returns: BTreeMap::new(),
            tabsets: BTreeMap::new(),
            right: None,
            panels: BTreeMap::new(),
            panel_workspace: None,
            panel_lock: None,
            sidebar_width: crate::theme::size::SIDEBAR,
            right_width: crate::theme::size::RIGHT_PANEL,
            assistant_width: crate::theme::size::ASSISTANT_PANEL,
            worker_width: crate::theme::size::WORKER_PANEL,
            assistant_session: None,
            sidebar_collapsed: false,
            settings_section: SettingsSection::General,
            device_filter: None,
            resume_seen: BTreeSet::new(),
            palette_open: false,
            modal: None,
            next_tab_id: 1,
        }
    }
}

fn default_assistant_width() -> f32 {
    crate::theme::size::ASSISTANT_PANEL
}

fn default_worker_width() -> f32 {
    crate::theme::size::WORKER_PANEL
}

pub fn ws_storage_key(ws: &WsKey) -> String {
    match ws.host {
        HostKey::Local => format!("local:{}", ws.id),
        HostKey::Device(d) => format!("{d}:{}", ws.id),
    }
}

impl UiState {
    /// A dialog, the palette or the settings lies over the workroom and has the keyboard.
    pub fn covered(&self) -> bool {
        self.modal.is_some() || self.palette_open || self.page == Page::Settings
    }

    /// Files open in any tab set, each once.
    pub fn open_files(&self) -> std::collections::BTreeSet<(WsKey, String)> {
        let tabs = self.tabsets.values().flat_map(|s| s.tabs.iter());
        tabs.filter_map(|t| if let TabKind::Doc { ws, path } = &t.kind { Some((*ws, path.clone())) } else { None })
            .collect()
    }

    pub fn shows_conversation(&self, key: (HostKey, SessionId)) -> bool {
        self.conversation_default ^ self.alternate_session_views.contains(&key)
    }

    pub fn set_conversation(&mut self, key: (HostKey, SessionId), conversation: bool) {
        if conversation == self.conversation_default {
            self.alternate_session_views.remove(&key);
        } else {
            self.alternate_session_views.insert(key);
        }
    }

    pub fn set_all_conversations(&mut self, conversation: bool) {
        self.conversation_default = conversation;
        self.alternate_session_views.clear();
    }

    /// The tab set the center shows: a workspace's own, or [`WsKey::GATHER`].
    pub fn shown(&self) -> Option<WsKey> {
        if self.gathering { Some(WsKey::GATHER) } else { self.selected_ws }
    }

    /// Where something opened from `ws` gets its tab: 모아 보기 keeps it while it is on screen.
    pub fn place_for(&self, ws: WsKey) -> WsKey {
        if self.gathering { WsKey::GATHER } else { ws }
    }

    fn panel_key(&self) -> String {
        // One panel for 모아 보기: it must not change its tab and width with every pane.
        self.shown().as_ref().map(ws_storage_key).unwrap_or_else(|| "global".into())
    }

    pub fn panel(&self) -> Option<&PanelState> {
        self.panels.get(&self.panel_key())
    }

    pub fn panel_mut(&mut self) -> &mut PanelState {
        self.panels.entry(self.panel_key()).or_default()
    }

    pub fn panel_target(&self) -> Option<PanelTarget> {
        self.panel().and_then(PanelState::current_target)
    }

    pub fn sync_panel(&mut self) {
        let key = self.panel_key();
        if self.panel_workspace.as_ref() != Some(&key) {
            if let Some(old) = &self.panel_workspace
                && let Some(p) = self.panels.get_mut(old)
            {
                if let Some(tab) = self.right {
                    p.selected = tab;
                }
                p.width = self.right_width;
            }
            let legacy_tab = self.right.unwrap_or_default();
            let legacy_width = self.right_width;
            let p = self.panels.entry(key.clone()).or_insert_with(|| PanelState {
                selected: legacy_tab,
                width: legacy_width,
                ..Default::default()
            });
            if let Some(locked) = self.panel_lock
                && p.current_target() != Some(locked)
            {
                p.stacks.clear();
            }
            self.right_width = if p.width.is_finite() {
                p.width.clamp(crate::theme::size::RIGHT_PANEL_MIN, crate::theme::size::RIGHT_PANEL_MAX)
            } else {
                crate::theme::size::RIGHT_PANEL
            };
            if self.right.is_some_and(|tab| !tab.is_global()) {
                self.right = Some(p.selected);
            }
            self.panel_workspace = Some(key);
        }
        let target = self.focused_session().map(|(host, session)| PanelTarget { host, session });
        let tab = self.right;
        let width = self.right_width;
        let locked = self.panel_lock;
        let p = self.panel_mut();
        p.pinned = locked.is_some();
        if let Some(locked) = locked {
            p.target = Some(locked);
        }
        p.follow(target);
        if let Some(tab) = tab {
            p.selected = tab;
        }
        p.width = width;
    }

    /// The right panel shows a worker (the drawer), not the list of them or another tab.
    pub fn shows_worker(&self) -> bool {
        self.right == Some(RightPanel::Workers)
            && self.panel().and_then(PanelState::current).is_some_and(|f| f.detail.is_worker())
    }

    fn worker_panel_width(&self) -> f32 {
        use crate::theme::size;
        if self.worker_width.is_finite() {
            self.worker_width.clamp(size::WORKER_PANEL_MIN, size::WORKER_PANEL_MAX)
        } else {
            size::WORKER_PANEL
        }
    }

    /// Whether a worker can be shown beside the center when `width` is what the sidebar leaves.
    pub fn worker_fits(&self, width: f32) -> bool {
        width - self.worker_panel_width() >= crate::theme::size::CENTER_MIN
    }

    /// The right panel's width for what it shows: the assistant and a worker have their own.
    pub fn panel_width(&self) -> f32 {
        use crate::theme::size;
        if self.right == Some(RightPanel::Assistant) {
            if self.assistant_width.is_finite() {
                self.assistant_width.clamp(size::ASSISTANT_PANEL_MIN, size::RIGHT_PANEL_MAX)
            } else {
                size::ASSISTANT_PANEL
            }
        } else if self.shows_worker() {
            self.worker_panel_width()
        } else {
            self.right_width.clamp(size::RIGHT_PANEL_MIN, size::RIGHT_PANEL_MAX)
        }
    }

    /// Drag the panel's left edge by `dx`: only the width of the tab it shows changes.
    pub fn resize_panel(&mut self, dx: f32) {
        use crate::theme::size;
        if self.right == Some(RightPanel::Assistant) {
            self.assistant_width = (self.panel_width() - dx).clamp(size::ASSISTANT_PANEL_MIN, size::RIGHT_PANEL_MAX);
        } else if self.shows_worker() {
            self.worker_width = self.panel_width() - dx;
            self.worker_width = self.worker_panel_width();
        } else {
            self.right_width = (self.panel_width() - dx).clamp(size::RIGHT_PANEL_MIN, size::RIGHT_PANEL_MAX);
            self.panel_mut().width = self.right_width;
        }
    }

    pub fn pin_panel(&mut self, pinned: bool) {
        self.panel_lock = if pinned { self.panel_target() } else { None };
        self.panel_mut().pin(pinned);
    }

    pub fn panel_entry_matches(&self, tab: RightPanel, target: Option<PanelTarget>) -> bool {
        self.right == Some(tab)
            && (if matches!(tab, RightPanel::Activity) || tab.is_global() {
                self.panel().is_none_or(|p| p.current().is_none())
            } else {
                self.panel_target() == target
            })
    }

    pub fn show_panel(&mut self, tab: RightPanel, target: Option<PanelTarget>) {
        self.sync_panel();
        if self.panel_lock.is_some() && target.is_some() {
            self.panel_lock = target;
        }
        let p = self.panel_mut();
        if let Some(target) = target {
            p.target = Some(target);
            p.stacks.remove(&tab);
        }
        p.selected = tab;
        self.right = Some(tab);
    }

    pub fn show_panel_root(&mut self, tab: RightPanel, target: Option<PanelTarget>) {
        self.show_panel(tab, target);
        self.panel_mut().stacks.remove(&tab);
    }

    pub fn push_panel(&mut self, tab: RightPanel, detail: PanelDetail, target: Option<PanelTarget>) {
        self.sync_panel();
        if self.panel_lock.is_some() && target.is_some() {
            self.panel_lock = target;
        }
        self.panel_mut().push(tab, detail, target);
        self.right = Some(tab);
    }

    /// Show a worker in the drawer. From one worker to another there is one step back, to where the
    /// drawer was opened from.
    pub fn show_worker(&mut self, detail: PanelDetail, target: Option<PanelTarget>) {
        self.sync_panel();
        let p = self.panel_mut();
        let open = p.selected == RightPanel::Workers && p.current().is_some_and(|f| f.detail.is_worker());
        if !open {
            return self.push_panel(RightPanel::Workers, detail, target);
        }
        if let Some(top) = p.stacks.get_mut(&RightPanel::Workers).and_then(|s| s.last_mut()) {
            top.detail = detail;
            top.target = target;
        }
        if self.panel_lock.is_some() && target.is_some() {
            self.panel_lock = target;
        }
        self.right = Some(RightPanel::Workers);
    }

    pub fn back_panel(&mut self) {
        self.panel_mut().back();
        if self.panel_lock.is_some() {
            self.panel_lock = self.panel_target();
        }
        self.right = Some(self.panel_mut().selected);
    }

    pub fn tabset(&self, ws: &WsKey) -> Option<&TabSet> {
        self.tabsets.get(&ws_storage_key(ws))
    }

    pub fn tabset_mut(&mut self, ws: &WsKey) -> &mut TabSet {
        self.tabsets.entry(ws_storage_key(ws)).or_default()
    }

    pub fn current_tabset(&self) -> Option<&TabSet> {
        self.shown().and_then(|w| self.tabset(&w))
    }

    fn alloc_tab_id(&mut self) -> TabId {
        let max_existing = self.tabsets.values().flat_map(|s| s.tabs.iter().map(|t| t.id)).max().unwrap_or(0);
        self.next_tab_id = self.next_tab_id.max(max_existing + 1);
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        id
    }

    /// Open (or focus, if already open) a tab in a workspace and make it active.
    pub fn open_tab(&mut self, ws: WsKey, kind: TabKind) -> TabId {
        let id = self.ensure_tab(ws, kind);
        self.tabset_mut(&ws).select_tab(id);
        id
    }

    pub fn open_tab_in_pane(&mut self, ws: WsKey, kind: TabKind, pane: PaneId) -> TabId {
        let id = self.ensure_tab(ws, kind);
        self.tabset_mut(&ws).show_in_pane(id, pane);
        id
    }

    pub(crate) fn ensure_tab(&mut self, ws: WsKey, kind: TabKind) -> TabId {
        if let Some(t) = self.tabset(&ws).and_then(|s| s.tabs.iter().find(|t| t.kind == kind)) {
            return t.id;
        }
        let id = self.alloc_tab_id();
        let set = self.tabset_mut(&ws);
        set.tabs.push(Tab { id, kind });
        id
    }

    pub fn open_file_preview(&mut self, file_ws: WsKey, path: &str) {
        let tab_ws = self.shown().unwrap_or(file_ws);
        let origin = self.tabset(&tab_ws).and_then(|s| Some((s.focused_pane?, s.focused_tab()?)));
        let preview = self.open_tab(tab_ws, TabKind::Doc { ws: file_ws, path: path.to_owned() });
        if let Some((pane, tab)) = origin.filter(|(_, tab)| *tab != preview) {
            self.preview_returns.insert(preview, (pane, tab));
        }
    }

    /// Close a tab in the view only. Runs and records continue.
    pub fn close_tab(&mut self, ws: &WsKey, id: TabId) {
        let return_to = self.preview_returns.remove(&id);
        self.preview_returns.retain(|_, (_, tab)| *tab != id);
        let set = self.tabset_mut(ws);
        if let Some((pane, tab)) = return_to
            && set.focused_tab() == Some(id)
            && set.tabs.iter().any(|t| t.id == tab)
            && set.pane_tab(pane).is_some_and(|shown| shown == id || shown == tab)
        {
            // Restore the original pane before removing a document. Closing a visible tab in
            // a split would otherwise collapse that pane or select an unrelated neighbor.
            set.show_in_pane(tab, pane);
        }
        set.close_tab(id);
    }

    pub fn find_tab(&self, id: TabId) -> Option<(WsKey, &Tab)> {
        for (k, set) in &self.tabsets {
            if let Some(t) = set.tabs.iter().find(|t| t.id == id) {
                return parse_ws_storage_key(k).map(|ws| (ws, t));
            }
        }
        None
    }

    pub fn focused_tab(&self) -> Option<&Tab> {
        let set = self.current_tabset()?;
        let id = set.focused_tab()?;
        set.tabs.iter().find(|t| t.id == id)
    }

    /// Session in the focused visible pane, for detail-panel consumers.
    pub fn focused_session(&self) -> Option<(HostKey, SessionId)> {
        let set = self.current_tabset()?;
        let id = set.focused_tab()?;
        match set.tabs.iter().find(|t| t.id == id)?.kind {
            TabKind::Terminal { host, session } => Some((host, session)),
            _ => None,
        }
    }
}

pub fn parse_ws_storage_key(k: &str) -> Option<WsKey> {
    let (h, id) = k.split_once(':')?;
    let id: Uuid = id.parse().ok()?;
    let host = if h == "local" { HostKey::Local } else { HostKey::Device(h.parse().ok()?) };
    Some(WsKey { host, id })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ended_session_fold_defaults_to_closed_and_persists_per_workspace_and_host() {
        let mut ui = UiState::default();
        let first = WsKey { host: HostKey::Local, id: Uuid::new_v4() };
        let second = WsKey { host: HostKey::Local, id: Uuid::new_v4() };
        let remote = WsKey { host: HostKey::Device(Uuid::new_v4()), id: first.id };
        assert!(ui.expanded_ended_sessions.is_empty());
        ui.expanded_ended_sessions.insert(first);
        let mut saved = serde_json::to_value(&ui).unwrap();
        let restored: UiState = serde_json::from_value(saved.clone()).unwrap();
        assert!(restored.expanded_ended_sessions.contains(&first));
        assert!(!restored.expanded_ended_sessions.contains(&second));
        assert!(!restored.expanded_ended_sessions.contains(&remote));
        saved.as_object_mut().unwrap().remove("expanded_ended_sessions");
        let legacy: UiState = serde_json::from_value(saved).unwrap();
        assert!(legacy.expanded_ended_sessions.is_empty());
    }

    fn panel_sessions() -> (UiState, WsKey, PanelTarget, PanelTarget) {
        let ws = WsKey { host: HostKey::Local, id: Uuid::new_v4() };
        let mut ui = UiState { selected_ws: Some(ws), ..Default::default() };
        let left = PanelTarget { host: ws.host, session: Uuid::new_v4() };
        let right = PanelTarget { host: ws.host, session: Uuid::new_v4() };
        ui.open_tab(ws, TabKind::Terminal { host: left.host, session: left.session });
        let right_tab = ui.ensure_tab(ws, TabKind::Terminal { host: right.host, session: right.session });
        let set = ui.tabset_mut(&ws);
        set.split_tab(
            right_tab,
            set.focused_pane.unwrap(),
            layout::Direction::Right,
            egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 900.0)),
            egui::vec2(200.0, 100.0),
        )
        .unwrap();
        ui.sync_panel();
        (ui, ws, left, right)
    }

    #[test]
    fn panel_tabs_have_a_fixed_order_and_unresolved_details_do_not_claim_another_session() {
        assert_eq!(
            RightPanel::ALL.map(|(_, label)| label).as_slice(),
            ["활동", "기록", "핀", "작업자", "메모", "비서"]
        );
        assert_eq!(RightPanel::ALL.last().map(|(tab, _)| *tab), Some(RightPanel::Assistant));
        let (mut ui, _, _, _) = panel_sessions();
        ui.push_panel(RightPanel::Workers, PanelDetail::Result { host: HostKey::Local, request: Uuid::new_v4() }, None);
        assert_eq!(ui.panel_target(), None);
    }

    #[test]
    fn panel_follows_the_focused_pane_and_unpin_returns_to_it() {
        let (mut ui, ws, left, right) = panel_sessions();
        ui.show_panel(RightPanel::Pins, Some(right));
        assert_eq!(ui.panel_target(), Some(right));
        ui.pin_panel(true);
        ui.tabset_mut(&ws).focused_pane = Some(1);
        ui.sync_panel();
        assert_eq!(ui.panel_target(), Some(right));
        ui.pin_panel(false);
        assert_eq!(ui.panel_target(), Some(left));
        ui.tabset_mut(&ws).focused_pane = Some(2);
        ui.sync_panel();
        assert_eq!(ui.panel_target(), Some(right));
        ui.tabset_mut(&ws).zoomed = true;
        ui.sync_panel();
        assert_eq!(ui.panel_target(), Some(right));
    }

    #[test]
    fn panel_entry_matches_both_tab_and_target() {
        let (mut ui, _, left, right) = panel_sessions();
        ui.show_panel(RightPanel::History, Some(right));
        assert!(ui.panel_entry_matches(RightPanel::History, Some(right)));
        assert!(!ui.panel_entry_matches(RightPanel::History, Some(left)));
        assert!(!ui.panel_entry_matches(RightPanel::Pins, Some(right)));
        ui.show_panel(RightPanel::Activity, None);
        assert!(ui.panel_entry_matches(RightPanel::Activity, Some(left)));
    }

    #[test]
    fn an_activity_entry_returns_from_workspace_details_to_the_global_list() {
        let (mut ui, ws, _, _) = panel_sessions();
        ui.show_panel(RightPanel::Activity, None);
        ui.push_panel(RightPanel::Activity, PanelDetail::Space { ws }, None);
        assert!(!ui.panel_entry_matches(RightPanel::Activity, None));
        ui.show_panel_root(RightPanel::Activity, None);
        assert!(ui.panel().unwrap().current().is_none());
        assert!(ui.panel_entry_matches(RightPanel::Activity, None));
    }

    #[test]
    fn tabs_keep_independent_stacks_and_back_returns_to_the_origin() {
        let (mut ui, _, left, right) = panel_sessions();
        ui.show_panel(RightPanel::Activity, None);
        let list = PanelDetail::WorkerList { host: left.host, session: left.session };
        let result = PanelDetail::Result { host: right.host, request: Uuid::new_v4() };
        ui.push_panel(RightPanel::Workers, list.clone(), Some(left));
        ui.push_panel(RightPanel::Workers, result.clone(), Some(right));
        ui.show_panel(RightPanel::History, None);
        let message = PanelDetail::Message(crate::views::history::Opened {
            host: left.host,
            anchor: runwick_core::api::records::Anchor::SessionEnd { id: left.session },
            before: 30,
            after: 0,
            terms: Vec::new(),
        });
        ui.push_panel(RightPanel::History, message.clone(), Some(left));
        ui.show_panel(RightPanel::Workers, None);
        assert_eq!(ui.panel().unwrap().current().unwrap().detail, result);
        ui.back_panel();
        assert_eq!(ui.panel_target(), Some(left));
        assert_eq!(ui.panel().unwrap().current().unwrap().detail, list);
        ui.back_panel();
        assert_eq!(ui.right, Some(RightPanel::Activity));
        ui.show_panel(RightPanel::History, None);
        assert_eq!(ui.panel().unwrap().current().unwrap().detail, message);
    }

    #[test]
    fn the_drawer_goes_between_workers_in_one_step_and_keeps_its_own_width() {
        let (mut ui, _, parent, worker) = panel_sessions();
        ui.show_panel(RightPanel::Workers, Some(parent));
        let list = ui.panel_width();
        let worker_detail = |face| PanelDetail::Worker { host: worker.host, session: worker.session, face };
        ui.show_worker(worker_detail(None), Some(worker));
        ui.show_worker(worker_detail(Some(WorkerFace::Screen)), Some(worker));
        let result = PanelDetail::Result { host: worker.host, request: Uuid::new_v4() };
        ui.show_worker(result.clone(), None);
        assert_eq!(ui.panel().unwrap().current().unwrap().detail, result);
        assert_eq!(ui.panel_width(), crate::theme::size::WORKER_PANEL);
        ui.resize_panel(-100.0);
        assert_eq!(ui.panel_width(), crate::theme::size::WORKER_PANEL + 100.0);
        ui.back_panel();
        assert!(ui.panel().unwrap().current().is_none(), "one step back to the list");
        assert_eq!((ui.panel_target(), ui.panel_width()), (Some(parent), list));
    }

    #[test]
    fn pinned_worker_detail_returns_to_the_original_parent_list() {
        let (mut ui, _, parent, worker) = panel_sessions();
        ui.show_panel(RightPanel::Workers, Some(parent));
        ui.pin_panel(true);
        ui.push_panel(
            RightPanel::Workers,
            PanelDetail::Result { host: worker.host, request: Uuid::new_v4() },
            Some(worker),
        );
        ui.sync_panel();
        assert_eq!(ui.panel_target(), Some(worker));
        ui.back_panel();
        ui.sync_panel();
        assert_eq!(ui.panel_target(), Some(parent));
        assert!(ui.panel().unwrap().current().is_none());
    }

    #[test]
    fn expanding_a_record_keeps_the_panel_detail_and_uses_distinct_tabs() {
        let (mut ui, ws, left, _) = panel_sessions();
        let anchor = runwick_core::api::records::Anchor::Message { id: Uuid::new_v4() };
        let detail = PanelDetail::Message(crate::views::history::Opened {
            host: left.host,
            anchor,
            before: 6,
            after: 6,
            terms: Vec::new(),
        });
        ui.push_panel(RightPanel::History, detail.clone(), Some(left));
        let a = ui.open_tab(ws, TabKind::Record { host: left.host, anchor });
        ui.sync_panel();
        assert_eq!(ui.panel().unwrap().current().unwrap().detail, detail);
        let b = ui.open_tab(
            ws,
            TabKind::Record {
                host: left.host,
                anchor: runwick_core::api::records::Anchor::Message { id: Uuid::new_v4() },
            },
        );
        assert_ne!(a, b);
        assert_eq!(ui.open_tab(ws, TabKind::Record { host: left.host, anchor }), a);
    }

    #[test]
    fn workspace_panel_selection_and_width_survive_serialization_without_details() {
        let (mut ui, first, _, right) = panel_sessions();
        ui.show_panel(RightPanel::Pins, Some(right));
        ui.right_width = 410.0;
        ui.sync_panel();
        let second = WsKey { host: HostKey::Device(Uuid::new_v4()), id: Uuid::new_v4() };
        ui.selected_ws = Some(second);
        ui.sync_panel();
        ui.show_panel(RightPanel::Workers, None);
        ui.right_width = 480.0;
        ui.push_panel(
            RightPanel::Workers,
            PanelDetail::Worker { host: right.host, session: right.session, face: None },
            Some(right),
        );
        ui.sync_panel();
        let mut restored: UiState = serde_json::from_value(serde_json::to_value(&ui).unwrap()).unwrap();
        restored.sync_panel();
        assert_eq!((restored.right, restored.right_width), (Some(RightPanel::Workers), 480.0));
        assert!(restored.panel().unwrap().current().is_none());
        restored.selected_ws = Some(first);
        restored.sync_panel();
        assert_eq!((restored.right, restored.right_width), (Some(RightPanel::Pins), 410.0));
    }

    #[test]
    fn pin_overrides_an_existing_detail_when_returning_to_another_workspace() {
        let (mut ui, first, left, right) = panel_sessions();
        ui.push_panel(
            RightPanel::Workers,
            PanelDetail::Worker { host: right.host, session: right.session, face: None },
            Some(right),
        );
        let second = WsKey { host: HostKey::Local, id: Uuid::new_v4() };
        ui.selected_ws = Some(second);
        ui.open_tab(second, TabKind::Terminal { host: left.host, session: left.session });
        ui.sync_panel();
        ui.pin_panel(true);
        ui.selected_ws = Some(first);
        ui.sync_panel();
        assert_eq!(ui.panel_target(), Some(left));
        assert!(ui.panel().unwrap().current().is_none());
        ui.pin_panel(false);
        assert_eq!(ui.panel_target(), Some(right));
    }

    #[test]
    fn old_detail_layouts_restore_without_losing_workspace_tabs() {
        let (ui, ws, _, right) = panel_sessions();
        for variant in ["Collab", "Result", "Space"] {
            let mut value = serde_json::to_value(&ui).unwrap();
            value.as_object_mut().unwrap().remove("panels");
            value["right"] = serde_json::json!({ variant: { "host": "Local", "session": right.session } });
            let mut restored: UiState = serde_json::from_value(value).unwrap();
            restored.sync_panel();
            assert_eq!(restored.tabset(&ws).unwrap().tabs.len(), 2);
            assert!(RightPanel::ALL.iter().any(|(tab, _)| Some(*tab) == restored.right));
        }
    }

    #[test]
    fn a_saved_assistant_tab_comes_back_and_older_layouts_get_the_assistant_defaults() {
        let (ui, _, _, _) = panel_sessions();
        let mut value = serde_json::to_value(&ui).unwrap();
        value["right"] = serde_json::json!("Assistant");
        let mut restored: UiState = serde_json::from_value(value.clone()).unwrap();
        restored.sync_panel();
        assert_eq!(restored.right, Some(RightPanel::Assistant));
        let fields = value.as_object_mut().unwrap();
        fields.remove("assistant_width");
        fields.remove("assistant_session");
        let older: UiState = serde_json::from_value(value).unwrap();
        assert_eq!(older.assistant_width, 560.0);
        assert_eq!(older.assistant_session, None);
    }

    #[test]
    fn the_assistant_tab_has_its_own_width() {
        let (mut ui, _, _, _) = panel_sessions();
        ui.show_panel(RightPanel::History, None);
        ui.resize_panel(-30.0);
        let others = ui.right_width;
        assert_eq!(others, 410.0);
        ui.show_panel(RightPanel::Assistant, None);
        assert_eq!(ui.panel_width(), 560.0, "the assistant does not take the other tabs' width");
        ui.resize_panel(40.0);
        assert_eq!((ui.assistant_width, ui.right_width), (520.0, others));
        ui.resize_panel(200.0);
        assert_eq!(ui.panel_width(), 480.0, "never narrower than the assistant's minimum");
        ui.resize_panel(-400.0);
        assert_eq!(ui.panel_width(), 640.0, "never wider than the panel's maximum");
        ui.show_panel(RightPanel::Pins, None);
        assert_eq!(ui.panel_width(), others);
        ui.resize_panel(50.0);
        assert_eq!((ui.right_width, ui.assistant_width), (360.0, 640.0));
        ui.sync_panel();
        let mut restored: UiState = serde_json::from_value(serde_json::to_value(&ui).unwrap()).unwrap();
        restored.sync_panel();
        assert_eq!((restored.right_width, restored.assistant_width), (360.0, 640.0));
    }

    #[test]
    fn the_assistant_stays_open_across_workspaces_whatever_session_is_focused() {
        let (mut ui, _, left, right) = panel_sessions();
        ui.show_panel(RightPanel::Assistant, None);
        assert!(ui.panel_entry_matches(RightPanel::Assistant, Some(left)));
        assert!(ui.panel_entry_matches(RightPanel::Assistant, Some(right)));
        let other = WsKey { host: HostKey::Local, id: Uuid::new_v4() };
        ui.panels.entry(ws_storage_key(&other)).or_default().selected = RightPanel::Pins;
        ui.selected_ws = Some(other);
        ui.sync_panel();
        assert_eq!(ui.right, Some(RightPanel::Assistant));
    }

    #[test]
    fn pinned_target_survives_workspace_switch_and_remote_host_is_part_of_identity() {
        let (mut ui, _, _, right) = panel_sessions();
        ui.pin_panel(true);
        let ws = WsKey { host: HostKey::Device(Uuid::new_v4()), id: Uuid::new_v4() };
        ui.selected_ws = Some(ws);
        ui.open_tab(ws, TabKind::Terminal { host: ws.host, session: right.session });
        ui.sync_panel();
        assert_eq!(ui.panel_target(), Some(right));
        ui.pin_panel(false);
        assert_eq!(ui.panel_target(), Some(PanelTarget { host: ws.host, session: right.session }));
    }

    #[test]
    fn open_tab_focuses_existing_and_close_moves_active() {
        let mut s = UiState::default();
        let ws = WsKey { host: HostKey::Local, id: Uuid::new_v4() };
        let a = s.open_tab(ws, TabKind::Start);
        let b = s.open_tab(ws, TabKind::History);
        assert_ne!(a, b);
        assert_eq!(s.open_tab(ws, TabKind::Start), a);
        assert_eq!(s.tabset(&ws).unwrap().focused_tab(), Some(a));
        s.close_tab(&ws, a);
        assert_eq!(s.tabset(&ws).unwrap().focused_tab(), Some(b));
        assert_eq!(parse_ws_storage_key(&ws_storage_key(&ws)), Some(ws));
    }

    #[test]
    fn opening_in_a_pane_preserves_other_panes_and_reuses_visible_tabs() {
        let (mut ui, ws, _, _) = panel_sessions();
        let original = ui.tabset(&ws).unwrap().panes();
        let right = original[1].0;
        let id = ui.open_tab_in_pane(ws, TabKind::Doc { ws, path: "README.md".into() }, right);
        assert_eq!(ui.tabset(&ws).unwrap().panes(), vec![original[0], (right, id)]);
        ui.open_tab_in_pane(ws, TabKind::Doc { ws, path: "README.md".into() }, original[0].0);
        assert_eq!(ui.tabset(&ws).unwrap().focused_pane, Some(right));
        assert_eq!(ui.tabset(&ws).unwrap().pane_tab(original[0].0), Some(original[0].1));
    }

    #[test]
    fn pane_layout_and_tab_order_are_scoped_to_workspace() {
        let (mut ui, first, _, _) = panel_sessions();
        let before = ui.tabset(&first).unwrap().clone();
        let other = WsKey { id: Uuid::new_v4(), ..first };
        let a = ui.open_tab(other, TabKind::Start);
        ui.open_tab(other, TabKind::History);
        ui.tabset_mut(&other).reorder(a, 2);
        ui.tabset_mut(&other).close_all_panes();
        assert_eq!(ui.tabset(&first), Some(&before));
    }
}
