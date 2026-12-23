//! Layout persistence: the UI state is saved to the host (`kv` key `ui.layout`) a second after
//! it changes and restored on the first connection. Restored selections are checked against
//! the host's records so deleted or archived items never stay selected.

use super::data;
use crate::App;
use crate::client::HostKey;
use crate::state::{TabKind, UiState, WsKey};
use runwick_core::api::host::{KvGet, KvKey, KvPut, KvSet};
use runwick_core::rpc::{RpcError, codes};
use std::time::{Duration, Instant};

pub const KEY: &str = "ui.layout";
const DEBOUNCE: Duration = Duration::from_secs(1);

type ShutdownSave = Box<dyn FnOnce(&mut App, Result<(), RpcError>) + Send>;

#[derive(Default)]
pub struct State {
    /// The saved layout has been applied (or there was none, or restoring is disabled).
    restored: bool,
    /// A workspace selected just now that the lists may not have yet (a folder opened, a worktree
    /// made): the selection waits for them.
    arriving: Option<(WsKey, Instant)>,
    /// A verification run with its own UI state neither restores nor saves the layout.
    fixed: bool,
    requested: bool,
    last_saved: Option<String>,
    /// The in-memory fallback after a failed restore. A retry must preserve newer local edits.
    unread_baseline: Option<String>,
    dirty_since: Option<Instant>,
    pending_writes: usize,
    shutdown_save: Option<ShutdownSave>,
}

/// How long a selected workspace may be missing from the lists.
const ARRIVES_WITHIN: Duration = Duration::from_secs(5);

impl State {
    pub fn note_selected(&mut self, ws: WsKey) {
        self.arriving = Some((ws, Instant::now()));
    }

    pub fn new(fixed: bool) -> Self {
        Self { restored: fixed, fixed, ..Default::default() }
    }
}

/// The saved layout has been applied (or there was none): later UI changes are not replaced.
pub fn is_restored(app: &App) -> bool {
    app.shell.layout.restored
}

/// First connection to this computer's host: fetch the saved layout once.
pub fn on_connected(app: &mut App) {
    let st = &app.shell.layout;
    if st.requested || (st.restored && st.unread_baseline.is_none()) {
        return;
    }
    app.shell.layout.requested = true;
    app.hub.call::<KvGet>(HostKey::Local, KvKey { key: KEY.into() }, |app, res| {
        let stored = match res {
            Ok(stored) => stored,
            Err(e) => {
                tracing::warn!("layout restore failed: {}", e.message);
                // Keep the existing offline layout usable after an unsuccessful restore.
                app.shell.layout.restored = true;
                app.shell.layout.requested = false;
                let layout = &mut app.shell.layout;
                if layout.unread_baseline.is_none() {
                    layout.unread_baseline = serde_json::to_string(&app.ui).ok();
                    layout.last_saved = layout.unread_baseline.clone();
                }
                continue_shutdown_save(app, Err(e));
                return;
            }
        };
        app.shell.layout.restored = true;
        let baseline = app.shell.layout.unread_baseline.take();
        let edited_during_outage = baseline.is_some() && serde_json::to_string(&app.ui).ok() != baseline;
        app.shell.layout.last_saved = None;
        if !edited_during_outage && let Some(value) = stored {
            match serde_json::from_value::<UiState>(without_retired(value)) {
                Ok(saved) => {
                    apply(app, saved);
                    app.shell.layout.last_saved = serde_json::to_string(&app.ui).ok();
                }
                Err(e) => tracing::warn!("saved layout ignored: {e}"),
            }
        }
        continue_shutdown_save(app, Ok(()));
    });
}

/// Tab kinds of removed features (the project wiki) that layouts saved by older versions hold.
const RETIRED_TABS: [&str; 2] = ["Wiki", "WikiGraph"];

/// A saved layout without the parts of removed features (wiki tabs, the 자동 작업 settings
/// section), so the rest of it still loads; `repair` then closes the panes those tabs were in.
fn without_retired(mut v: serde_json::Value) -> serde_json::Value {
    if v.get("settings_section").and_then(serde_json::Value::as_str) == Some("Automation") {
        v["settings_section"] = "General".into();
    }
    let sets = v.get_mut("tabsets").and_then(serde_json::Value::as_object_mut);
    for set in sets.into_iter().flat_map(|s| s.values_mut()) {
        if let Some(tabs) = set.get_mut("tabs").and_then(serde_json::Value::as_array_mut) {
            tabs.retain(|t| {
                !t.get("kind")
                    .and_then(serde_json::Value::as_object)
                    .is_some_and(|k| RETIRED_TABS.iter().any(|r| k.contains_key(*r)))
            });
        }
    }
    v
}

fn apply(app: &mut App, saved: UiState) {
    let modal = app.ui.modal.take();
    let search = std::mem::take(&mut app.ui.project_search);
    app.ui = saved;
    for set in app.ui.tabsets.values_mut() {
        set.repair();
    }
    app.ui.modal = modal;
    app.ui.project_search = search;
    // Always come back to the workroom (or the welcome page), not into settings.
    if app.ui.page == crate::state::Page::Settings {
        app.ui.page = crate::state::Page::Work;
    }
    app.ui.sidebar_width = app.ui.sidebar_width.clamp(crate::theme::size::SIDEBAR_MIN, crate::theme::size::SIDEBAR_MAX);
    app.ui.right_width =
        app.ui.right_width.clamp(crate::theme::size::RIGHT_PANEL_MIN, crate::theme::size::RIGHT_PANEL_MAX);
}

/// Save the layout a moment after it last changed.
pub fn tick(app: &mut App, ctx: &egui::Context) {
    if !app.shell.layout.restored || app.shell.layout.fixed {
        return;
    }
    let Ok(now_json) = serde_json::to_string(&app.ui) else { return };
    if app.shell.layout.last_saved.as_deref() == Some(now_json.as_str()) {
        app.shell.layout.dirty_since = None;
        return;
    }
    let since = *app.shell.layout.dirty_since.get_or_insert_with(Instant::now);
    let waited = since.elapsed();
    if waited >= DEBOUNCE {
        let _ = save_now(app, now_json);
    } else {
        ctx.request_repaint_after(DEBOUNCE - waited);
    }
}

/// Write the layout immediately (window closing).
pub fn flush(app: &mut App) {
    if !app.shell.layout.restored || app.shell.layout.fixed {
        return;
    }
    if let Ok(json) = serde_json::to_string(&app.ui)
        && app.shell.layout.last_saved.as_deref() != Some(json.as_str())
    {
        let _ = save_now(app, json);
    }
}

fn save_now(app: &mut App, json: String) -> Result<(), RpcError> {
    let value = serde_json::from_str(&json).map_err(RpcError::internal)?;
    if !app.hub.state(HostKey::Local).is_connected() {
        return Err(RpcError::new(codes::DISCONNECTED, "실행 관리자에 연결되지 않아 창 배치를 저장하지 못했어요"));
    }
    app.shell.layout.last_saved = Some(json);
    app.shell.layout.dirty_since = None;
    app.shell.layout.pending_writes += 1;
    app.hub.call::<KvPut>(HostKey::Local, KvSet { key: KEY.into(), value }, |app, res| {
        let st = &mut app.shell.layout;
        st.pending_writes -= 1;
        if res.is_err() || st.pending_writes > 0 {
            st.last_saved = None;
        }
        continue_shutdown_save(app, res);
    });
    Ok(())
}

/// Ensure any older writes have settled and both snapshots match the current window.
pub(crate) fn save_before_shutdown(app: &mut App, done: impl FnOnce(&mut App, Result<(), RpcError>) + Send + 'static) {
    if app.shell.layout.shutdown_save.is_some() {
        done(app, Err(RpcError::new(codes::BUSY, "종료 전에 창 상태를 저장하고 있어요")));
        return;
    }
    app.shell.layout.shutdown_save = Some(Box::new(done));
    continue_shutdown_save(app, Ok(()));
}

/// Each reply rechecks both current snapshots, including edits made during the save.
pub(crate) fn continue_shutdown_save(app: &mut App, result: Result<(), RpcError>) {
    if app.shell.layout.shutdown_save.is_none() {
        return;
    }
    let result = result.and_then(|()| shutdown_snapshots_ready(app));
    if matches!(result, Ok(false)) {
        return;
    }
    let done = app.shell.layout.shutdown_save.take().expect("pending shutdown save");
    done(app, result.map(|_| ()));
}

fn shutdown_snapshots_ready(app: &mut App) -> Result<bool, RpcError> {
    if !app.hub.state(HostKey::Local).is_connected() {
        return Err(RpcError::new(codes::DISCONNECTED, "실행 관리자에 연결되지 않아 창 상태를 저장하지 못했어요"));
    }
    // Read saved values first so an early quit cannot overwrite drafts or a layout still loading.
    if !app.shell.layout.restored || app.shell.layout.unread_baseline.is_some() {
        on_connected(app);
        return Ok(false);
    }
    if !crate::views::docs::drafts_ready_for_shutdown(app)? || app.shell.layout.pending_writes > 0 {
        return Ok(false);
    }
    if app.shell.layout.fixed {
        return Ok(true);
    }
    let json = serde_json::to_string(&app.ui).map_err(RpcError::internal)?;
    if app.shell.layout.last_saved.as_deref() == Some(&json) {
        return Ok(true);
    }
    save_now(app, json)?;
    Ok(false)
}

/// Drop selections and tabs that point at records that no longer exist or are archived, and
/// pick a workspace when none is selected. Runs only on complete, successful lists.
pub fn validate(app: &mut App) {
    if !app.shell.layout.restored {
        return;
    }
    let (Some(projects), Some(workspaces)) = (data::projects(app).data, data::workspaces(app).data) else { return };
    let live_projects: Vec<_> = data::visible_projects(&projects).map(|p| p.id).collect();
    if let Some((ws, at)) = app.shell.layout.arriving {
        let here = data::find_ws(&workspaces, &ws).is_some_and(|w| live_projects.contains(&w.project_id));
        if !here && app.ui.selected_ws == Some(ws) && at.elapsed() < ARRIVES_WITHIN {
            return;
        }
        app.shell.layout.arriving = None;
    }
    let ui = &mut app.ui;
    ui.expanded_projects.retain(|p| live_projects.contains(p));
    if ui.selected_project.is_some_and(|p| !live_projects.contains(&p)) {
        ui.selected_project = None;
    }
    let ws_ok = |k: &WsKey| data::find_ws(&workspaces, k).is_some_and(|w| live_projects.contains(&w.project_id));
    if ui.selected_ws.is_some_and(|k| !ws_ok(&k)) {
        ui.selected_ws = None;
    }
    // Tabs of workspaces that are gone, and tabs that point into removed projects.
    ui.tabsets.retain(|k, _| crate::state::parse_ws_storage_key(k).is_some_and(|k| k == WsKey::GATHER || ws_ok(&k)));
    for set in ui.tabsets.values_mut() {
        let before = set.tabs.len();
        set.tabs.retain(|t| match &t.kind {
            TabKind::Timeline { project: Some(p) } => live_projects.contains(p),
            _ => true,
        });
        if set.tabs.len() != before {
            fix_active(set);
        }
    }
    if ui.selected_ws.is_none() {
        let pick = ui
            .selected_project
            .and_then(|p| best_workspace(&workspaces, p))
            .or_else(|| live_projects.first().and_then(|p| best_workspace(&workspaces, *p)));
        if let Some(w) = pick {
            ui.selected_project = Some(w.project_id);
            ui.selected_ws = Some(data::ws_key(w));
            ui.expanded_projects.insert(w.project_id);
        }
    } else if let Some(w) = ui.selected_ws.and_then(|k| data::find_ws(&workspaces, &k)) {
        ui.selected_project = Some(w.project_id);
    }
}

/// The workspace to open for a project: most recently used, else the default one.
pub fn best_workspace(
    list: &[runwick_core::api::projects::Workspace],
    project: uuid::Uuid,
) -> Option<&runwick_core::api::projects::Workspace> {
    list.iter()
        .filter(|w| w.project_id == project && !w.archived)
        .max_by_key(|w| (w.last_used_at, matches!(w.kind, runwick_core::api::projects::WorkspaceKind::Default)))
}

/// Keep every visible pane and its focus pointing at existing tabs.
pub fn fix_active(set: &mut crate::state::TabSet) {
    set.repair();
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::state::{Tab, TabSet};

    pub fn mark_restored(app: &mut App) {
        app.shell.layout.restored = true;
    }

    pub fn age_selection(app: &mut App) {
        if let Some((_, at)) = &mut app.shell.layout.arriving {
            *at -= ARRIVES_WITHIN;
        }
    }

    #[test]
    fn fix_active_prunes_missing_panes_and_keeps_the_valid_survivor() {
        use crate::state::layout::{Axis, Node};
        let mut set = TabSet {
            tabs: vec![Tab { id: 1, kind: TabKind::Start }, Tab { id: 2, kind: TabKind::History }],
            layout: Some(Node::Split {
                axis: Axis::Horizontal,
                children: vec![Node::Pane { id: 1, tab: 9 }, Node::Pane { id: 2, tab: 2 }],
                shares: vec![0.5, 0.5],
            }),
            focused_pane: Some(1),
            ..Default::default()
        };
        fix_active(&mut set);
        assert_eq!(set.focused_tab(), Some(2));
        assert_eq!(set.pane_count(), 1);
        assert_eq!(set.focused_pane, Some(2));
    }

    #[test]
    fn layout_round_trips_through_json() {
        let mut ui = UiState::default();
        let ws = WsKey { host: HostKey::Local, id: uuid::Uuid::new_v4() };
        ui.open_tab(ws, TabKind::History);
        ui.sidebar_width = 300.0;
        let json = serde_json::to_value(&ui).unwrap();
        let back: UiState = serde_json::from_value(json).unwrap();
        assert_eq!(back.sidebar_width, 300.0);
        assert_eq!(back.tabset(&ws).unwrap().tabs.len(), 1);
    }

    #[test]
    fn a_layout_with_wiki_tabs_from_an_older_version_still_loads() {
        let ws = uuid::Uuid::new_v4();
        let project = uuid::Uuid::new_v4();
        let mut saved = serde_json::to_value(UiState::default()).unwrap();
        saved["tabsets"] = serde_json::json!({
            (format!("local:{ws}")): {
                "tabs": [
                    { "id": 1, "kind": "History" },
                    { "id": 2, "kind": { "Wiki": { "project": project, "page": null } } },
                    { "id": 3, "kind": { "WikiGraph": { "project": project } } }
                ],
                "layout": { "Split": { "axis": "Horizontal", "children": [
                    { "Pane": { "id": 1, "tab": 1 } }, { "Pane": { "id": 2, "tab": 2 } }
                ], "shares": [0.5, 0.5] } },
                "focused_pane": 2,
                "next_pane_id": 3
            }
        });
        saved["sidebar_width"] = 300.0.into();
        saved["settings_section"] = "Automation".into();
        assert!(serde_json::from_value::<UiState>(saved.clone()).is_err(), "the old layout no longer parses as is");
        let mut ui: UiState = serde_json::from_value(without_retired(saved)).unwrap();
        assert_eq!(ui.sidebar_width, 300.0);
        assert_eq!(ui.settings_section, crate::state::SettingsSection::General);
        let set = ui.tabsets.values_mut().next().unwrap();
        set.repair();
        assert_eq!(set.tabs.iter().map(|t| t.id).collect::<Vec<_>>(), [1]);
        assert_eq!(set.panes(), [(1, 1)]);
        assert_eq!(set.focused_tab(), Some(1));
    }
}

#[cfg(test)]
mod shutdown_tests;
