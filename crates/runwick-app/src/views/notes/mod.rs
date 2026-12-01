//! Window-owned notes and buffers shared by center tabs and the global memo panel.
mod editor;
mod list;
pub(crate) mod model;
mod recovery;
mod target;

use crate::App;
use crate::client::HostKey;
use crate::state::{RightPanel, TabKind, WsKey};
pub(crate) use list::create_in_pane;
pub use list::{create, open, project_list, rename, show_sidebar, timeline_list};
use model::{Draft, Flush};
use runwick_core::api::notes::*;
use runwick_core::api::projects::ById;
use runwick_core::rpc::{codes, topic};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;
use uuid::Uuid;

#[derive(Default)]
pub struct State {
    pub entries: BTreeMap<Uuid, Draft>,
    lists: BTreeMap<Uuid, list::CachedList>,
    md: egui_commonmark::CommonMarkCache,
    last_terminal: BTreeMap<WsKey, Vec<crate::state::TabId>>,
    pending_send: Option<target::Pending>,
    previous_ws: Option<WsKey>,
    previous_panel: Option<RightPanel>,
    pub(super) delete: Option<Uuid>,
    pub(super) deleting: bool,
    recovery: recovery::State,
    close_pending: bool,
    allow_close: bool,
}

pub fn show_global(app: &mut App, ui: &mut egui::Ui) {
    let q = app.hub.query::<NotesList>(HostKey::Local, &ListNotes { project_id: None, ..Default::default() });
    if app.hub.state(HostKey::Local).is_connected()
        && !q.loading
        && q.error.is_none()
        && let Some(notes) = q.data
    {
        for note in notes.iter() {
            observe_ref(app, note);
        }
    }
    let local = app.feat.notes.entries.values().find(|d| d.base.project_id.is_none()).map(|d| d.base.id);
    if let Some(id) = local {
        show(app, ui, id);
    } else if let Some(error) = q.error {
        ui.colored_label(crate::theme::c::YELLOW, &error.message);
        if ui.button("다시 시도").clicked() {
            app.hub.invalidate(HostKey::Local, &[topic::NOTES]);
        }
    } else {
        ui.label("메모를 불러오고 있어요…");
    }
}

pub fn show(app: &mut App, ui: &mut egui::Ui, id: Uuid) {
    let q = app.hub.query::<NotesGet>(HostKey::Local, &ById { id });
    if app.hub.state(HostKey::Local).is_connected()
        && !q.loading
        && q.error.is_none()
        && let Some(note) = q.data
    {
        observe_ref(app, &note);
    }
    if let Some(error) = q.error {
        if error.code == codes::NOT_FOUND && !q.loading {
            missing(app, id);
        } else if !app.feat.notes.entries.contains_key(&id) {
            ui.label(&error.message);
            if ui.button("다시 시도").clicked() {
                app.hub.invalidate(HostKey::Local, &[topic::NOTES]);
            }
        }
    }
    if app.feat.notes.entries.contains_key(&id) {
        editor::show(app, ui, id);
    } else {
        ui.label("노트를 불러오고 있어요…");
    }
}

fn observe(app: &mut App, note: Note) {
    repair_scope(app, &note);
    match app.feat.notes.entries.get_mut(&note.id) {
        Some(d) => d.observe(note),
        None => {
            app.feat.notes.entries.insert(note.id, Draft::new(note));
        }
    }
}

fn observe_ref(app: &mut App, note: &Note) {
    let changed =
        app.feat.notes.entries.get(&note.id).is_none_or(|d| d.deleted || d.base.updated_at != note.updated_at);
    if changed {
        observe(app, note.clone());
    } else {
        repair_scope(app, note);
    }
}

fn repair_scope(app: &mut App, note: &Note) {
    let Some(workspaces) = crate::shell::data::workspaces(app).data else { return };
    repair_scope_with(&mut app.ui, note, |ws| crate::shell::data::find_ws(&workspaces, &ws).map(|w| w.project_id));
}

fn repair_scope_with(ui: &mut crate::state::UiState, note: &Note, project_of: impl Fn(WsKey) -> Option<Uuid>) {
    for (key, set) in &mut ui.tabsets {
        let project = crate::state::parse_ws_storage_key(key).and_then(&project_of);
        if project.is_some() && project != note.project_id {
            set.tabs.retain(|t| !matches!(t.kind, TabKind::Note { id } if id == note.id));
            set.repair();
        }
    }
}

fn missing(app: &mut App, id: Uuid) {
    if let Some(d) = app.feat.notes.entries.get_mut(&id) {
        if d.dirty() || d.saving.is_some() {
            d.deleted = true;
            d.error = Some("다른 창에서 삭제한 노트예요. 초안을 복사하거나 새 노트로 보관할 수 있어요".into());
        } else {
            app.feat.notes.entries.remove(&id);
        }
    }
    remove_tabs(&mut app.ui, id);
}

pub(crate) fn remove_tabs(ui: &mut crate::state::UiState, id: Uuid) {
    for set in ui.tabsets.values_mut() {
        set.tabs.retain(|t| !matches!(t.kind, TabKind::Note { id: note } if note == id));
        set.repair();
    }
}

pub fn title(app: &App, id: Uuid) -> String {
    app.feat.notes.entries.get(&id).map(|d| d.title.clone()).unwrap_or_else(|| "노트".into())
}

pub fn flush(app: &mut App, reason: Flush) {
    for d in app.feat.notes.entries.values_mut() {
        d.request_flush(reason);
    }
    save_due(app);
    recovery::persist(app);
}

fn save_due(app: &mut App) {
    let now = Instant::now();
    let due: Vec<_> =
        app.feat.notes.entries.iter_mut().filter(|(_, d)| d.due(now)).map(|(id, d)| (*id, d.start_save())).collect();
    for (id, params) in due {
        app.hub.call::<NotesUpdate>(HostKey::Local, params, move |app, res| {
            if let Some(d) = app.feat.notes.entries.get_mut(&id) {
                match res {
                    Ok(note) => d.saved(note),
                    Err(e) => {
                        d.saving = None;
                        let current = (e.code == codes::CONFLICT)
                            .then(|| {
                                e.data
                                    .as_ref()
                                    .and_then(|v| v.get("current"))
                                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                            })
                            .flatten();
                        let handled = current.is_some();
                        if let Some(current) = current {
                            d.authoritative(current);
                        }
                        if e.code == codes::NOT_FOUND {
                            d.deleted = true;
                        }
                        if !handled || d.conflict.is_some() {
                            d.error = Some(e.message);
                        }
                    }
                }
            }
            app.hub.invalidate(HostKey::Local, &[topic::NOTES]);
            recovery::persist(app);
        });
    }
}

pub fn init(app: &mut App) {
    recovery::restore(app);
}

pub fn tick(app: &mut App, ctx: &egui::Context) {
    target::track(app);
    let st = &mut app.feat.notes;
    let changed_ws = st.previous_ws != app.ui.selected_ws;
    let changed_panel = st.previous_panel != app.ui.right;
    st.previous_ws = app.ui.selected_ws;
    st.previous_panel = app.ui.right;
    if changed_ws {
        flush(app, Flush::WorkspaceChange);
    }
    if changed_panel {
        flush(app, Flush::PanelChange);
    }
    let ids: BTreeSet<_> = app
        .ui
        .tabsets
        .values()
        .flat_map(|s| s.tabs.iter())
        .filter_map(|t| match t.kind {
            TabKind::Note { id } => Some(id),
            _ => None,
        })
        .chain(app.feat.notes.entries.keys().copied())
        .collect();
    for id in ids {
        let q = app.hub.query::<NotesGet>(HostKey::Local, &ById { id });
        if app.hub.state(HostKey::Local).is_connected()
            && !q.loading
            && q.error.is_none()
            && let Some(note) = q.data
        {
            observe_ref(app, &note);
        }
        if !q.loading && q.error.is_some_and(|e| e.code == codes::NOT_FOUND) {
            missing(app, id);
        }
    }
    save_due(app);
    recovery::persist(app);
    if app.feat.notes.entries.values().any(|d| d.dirty() || d.saving.is_some()) {
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    }
    if !app.feat.notes.allow_close && ctx.input(|i| i.viewport().close_requested()) {
        flush(app, Flush::WindowClose);
        if has_unsaved(app) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            app.feat.notes.close_pending = true;
        }
    }
    if app.feat.notes.close_pending && !has_unsaved(app) {
        app.feat.notes.close_pending = false;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }
    target::finish_pending(app, ctx);
}

pub fn show_overlays(app: &mut App, ctx: &egui::Context) {
    list::delete_dialog(app, ctx);
    recovery::show(app, ctx);
}

pub fn has_unsaved(app: &App) -> bool {
    app.feat.notes.entries.values().any(|d| d.dirty() || d.saving.is_some())
}

pub fn on_exit(app: &mut App) {
    flush(app, Flush::WindowClose);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn note_tabs_round_trip_and_deletion_repairs_split() {
        let mut ui = crate::state::UiState::default();
        let ws = WsKey { host: HostKey::Local, id: Uuid::new_v4() };
        let id = Uuid::new_v4();
        let start = ui.open_tab(ws, TabKind::Start);
        let note = ui.ensure_tab(ws, TabKind::Note { id });
        let pane = ui.tabset(&ws).unwrap().focused_pane.unwrap();
        ui.tabset_mut(&ws)
            .split_tab(
                note,
                pane,
                crate::state::layout::Direction::Right,
                egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 800.0)),
                egui::vec2(280.0, 240.0),
            )
            .unwrap();
        let mut restored: crate::state::UiState = serde_json::from_value(serde_json::to_value(ui).unwrap()).unwrap();
        assert!(restored.tabset(&ws).unwrap().tabs.iter().any(|t| t.kind == TabKind::Note { id }));
        remove_tabs(&mut restored, id);
        assert_eq!(restored.tabset(&ws).unwrap().tabs.len(), 1);
        assert_eq!(restored.tabset(&ws).unwrap().focused_tab(), Some(start));
    }
    #[test]
    fn fixture_keeps_global_memo_across_workspaces_and_prunes_wrong_project_notes() {
        let mut ui: crate::state::UiState =
            serde_json::from_str(include_str!("../../shell/panes/fixtures/notes-ui.json")).unwrap();
        ui.sync_panel();
        assert_eq!(ui.right, Some(RightPanel::Memo));
        let first = ui.selected_ws.unwrap();
        let other = WsKey { host: HostKey::Local, id: Uuid::new_v4() };
        ui.panels.entry(crate::state::ws_storage_key(&other)).or_default().selected = RightPanel::Pins;
        ui.selected_ws = Some(other);
        ui.sync_panel();
        assert_eq!(ui.right, Some(RightPanel::Memo));
        let id = Uuid::parse_str("33333333-3333-4333-8333-333333333333").unwrap();
        ui.open_tab(other, TabKind::Note { id });
        let project = Uuid::new_v4();
        let now = runwick_core::now();
        let note = Note {
            id,
            project_id: Some(project),
            title: "노트".into(),
            body: String::new(),
            position: 0,
            created_at: now,
            updated_at: now,
        };
        repair_scope_with(&mut ui, &note, |ws| Some(if ws == other { project } else { Uuid::nil() }));
        assert!(!ui.tabset(&first).unwrap().tabs.iter().any(|t| t.kind == TabKind::Note { id }));
        assert!(ui.tabset(&other).unwrap().tabs.iter().any(|t| t.kind == TabKind::Note { id }));
    }
}
