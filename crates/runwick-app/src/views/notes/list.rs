use super::{Draft, observe, remove_tabs};
use crate::App;
use crate::client::{HostKey, Query};
use crate::state::TabKind;
use runwick_core::api::notes::*;
use runwick_core::api::projects::{ById, ProjectId};
use runwick_core::rpc::topic;
use uuid::Uuid;

pub(super) struct CachedList {
    versions: Vec<(Uuid, runwick_core::Ts)>,
    data: std::sync::Arc<Vec<Note>>,
}

pub fn project_list(app: &mut App, project: ProjectId) -> Query<Vec<Note>> {
    let mut pages = Vec::new();
    let mut offset = 0;
    loop {
        let q = app.hub.query::<NotesList>(
            HostKey::Local,
            &ListNotes { project_id: Some(project), offset, limit: NOTES_PAGE_SIZE },
        );
        if !app.hub.state(HostKey::Local).is_connected() || q.loading || q.error.is_some() || q.data.is_none() {
            return Query {
                data: app.feat.notes.lists.get(&project).map(|c| c.data.clone()),
                error: q.error,
                loading: q.loading || !app.hub.state(HostKey::Local).is_connected(),
            };
        }
        let page = q.data.unwrap();
        let count = page.len();
        offset += count;
        pages.push(page);
        if count < NOTES_PAGE_SIZE {
            break;
        }
    }
    let versions: Vec<_> = pages.iter().flat_map(|p| p.iter()).map(|n| (n.id, n.updated_at)).collect();
    if app.feat.notes.lists.get(&project).is_none_or(|c| c.versions != versions) {
        let data = std::sync::Arc::new(pages.iter().flat_map(|p| p.iter().cloned()).collect());
        app.feat.notes.lists.insert(project, CachedList { versions, data });
    }
    Query { data: app.feat.notes.lists.get(&project).map(|c| c.data.clone()), error: None, loading: false }
}

fn workspace_for(app: &mut App, project: ProjectId) -> Option<crate::state::WsKey> {
    let list = crate::shell::data::workspaces(app).data?;
    if let Some(ws) = app.ui.selected_ws
        && crate::shell::data::find_ws(&list, &ws).is_some_and(|w| w.project_id == project)
    {
        return Some(ws);
    }
    crate::shell::layout::best_workspace(&list, project).map(crate::shell::data::ws_key)
}

fn open_known(app: &mut App, note: Note, rename: bool) {
    let id = note.id;
    if let Some(project) = note.project_id {
        if let Some(ws) = workspace_for(app, project) {
            crate::shell::actions::select_workspace(app, project, ws);
            app.ui.open_tab(ws, TabKind::Note { id });
        } else {
            app.toast_info("이 프로젝트의 작업 공간을 먼저 열어 주세요");
        }
    } else {
        app.ui.show_panel_root(crate::state::RightPanel::Memo, None);
    }
    if !app.feat.notes.entries.contains_key(&id) {
        observe(app, note);
    }
    if rename && let Some(d) = app.feat.notes.entries.get_mut(&id) {
        d.focus_title = true;
    }
}

pub fn open(app: &mut App, id: Uuid) {
    open_or_rename(app, id, false);
}

pub fn rename(app: &mut App, id: Uuid) {
    open_or_rename(app, id, true);
}

fn open_or_rename(app: &mut App, id: Uuid, rename: bool) {
    if let Some(d) = app.feat.notes.entries.get(&id) {
        let note = d.base.clone();
        open_known(app, note, rename);
        return;
    }
    app.hub.call::<NotesGet>(HostKey::Local, ById { id }, move |app, res| match res {
        Ok(note) => open_known(app, note, rename),
        Err(e) => app.toast_error(&e.message),
    });
}

pub fn create(app: &mut App) {
    let Some(project) = app.ui.selected_project else {
        app.toast_info("먼저 프로젝트를 골라 주세요");
        return;
    };
    create_for(app, project, None);
}

pub(crate) fn create_in_pane(app: &mut App, project: ProjectId, target: crate::shell::panes::Target) {
    create_for(app, project, Some(target));
}

fn create_for(app: &mut App, project: ProjectId, target: Option<crate::shell::panes::Target>) {
    let Some(ws) = workspace_for(app, project) else {
        app.toast_info("이 프로젝트의 작업 공간을 먼저 열어 주세요");
        return;
    };
    crate::shell::actions::select_workspace(app, project, ws);
    app.hub.call::<NotesCreate>(
        HostKey::Local,
        CreateNote { project_id: Some(project), title: "새 노트".into(), body: String::new() },
        move |app, res| match res {
            Ok(note) => {
                let id = note.id;
                observe(app, note);
                if app.ui.selected_ws == Some(ws) {
                    if let Some(target) = target {
                        crate::shell::panes::place_kind(app, ws, TabKind::Note { id }, target);
                    } else {
                        open(app, id);
                    }
                } else {
                    app.ui.ensure_tab(ws, TabKind::Note { id });
                }
                app.feat.notes.entries.get_mut(&id).unwrap().focus_title = true;
                app.hub.invalidate(HostKey::Local, &[topic::NOTES]);
            }
            Err(e) => app.toast_error(&e.message),
        },
    );
}

pub(super) fn recover(app: &mut App, draft: Draft, extra: Option<Uuid>) {
    let old_id = draft.base.id;
    let project_id = recovery_project(draft.base.project_id, app.ui.selected_project);
    if project_id.is_none() {
        app.toast_info("초안을 보관할 프로젝트를 먼저 골라 주세요");
        return;
    }
    app.hub.call::<NotesCreate>(
        HostKey::Local,
        CreateNote { project_id, title: draft.title, body: draft.body },
        move |app, res| match res {
            Ok(note) => {
                let id = note.id;
                if let Some(extra) = extra {
                    app.feat.notes.recovery.extra.remove(&extra);
                } else {
                    app.feat.notes.entries.remove(&old_id);
                }
                observe(app, note);
                open(app, id);
                app.hub.invalidate(HostKey::Local, &[topic::NOTES]);
            }
            Err(e) => app.toast_error(&e.message),
        },
    );
}

#[derive(Clone)]
struct Drag {
    project: ProjectId,
    id: Uuid,
}

pub fn show_sidebar(app: &mut App, ui: &mut egui::Ui) {
    let Some(project) = app.ui.selected_project else {
        ui.label("프로젝트를 고르면 노트를 볼 수 있어요");
        return;
    };
    if ui.button("+ 새 노트").clicked() {
        create(app);
    }
    let q = project_list(app, project);
    let Some(notes) = q.data else {
        ui.label(q.error.map(|e| e.message).unwrap_or_else(|| "노트를 불러오고 있어요…".into()));
        return;
    };
    let notes = super::model::ordered(&notes);
    if notes.is_empty() {
        ui.label("아직 노트가 없어요. 다음 작업에 필요한 내용을 적어 보세요.");
    }
    let mut reorder = None;
    for note in &notes {
        let selected = app.ui.focused_tab().is_some_and(|t| t.kind == TabKind::Note { id: note.id });
        let response = ui
            .add(egui::Button::selectable(selected, &note.title).sense(egui::Sense::click_and_drag()))
            .on_hover_text("눌러서 열고, 끌어서 순서를 바꿔요");
        response.dnd_set_drag_payload(Drag { project, id: note.id });
        if response.clicked() {
            open_known(app, (*note).clone(), false);
        }
        if response.double_clicked() {
            open_known(app, (*note).clone(), true);
        }
        response.context_menu(|ui| {
            if ui.button("이름 바꾸기").clicked() {
                open_known(app, (*note).clone(), true);
                ui.close();
            }
            if ui.button("삭제").clicked() {
                if !app.feat.notes.entries.contains_key(&note.id) {
                    super::observe_ref(app, note);
                }
                app.feat.notes.delete = Some(note.id);
                ui.close();
            }
        });
        if let Some(drag) = response.dnd_release_payload::<Drag>()
            && drag.project == project
            && drag.id != note.id
        {
            let after = ui.input(|i| i.pointer.interact_pos()).is_some_and(|p| p.y >= response.rect.center().y);
            reorder = Some((drag.id, note.id, after));
        }
    }
    if reorder.is_some() && (q.loading || q.error.is_some()) {
        app.toast_info("노트 목록을 불러온 뒤 순서를 바꿔 주세요");
        return;
    }
    if let Some((id, before, after)) = reorder {
        let mut order: Vec<_> = notes.iter().map(|n| n.id).filter(|n| *n != id).collect();
        let at = order.iter().position(|n| *n == before).unwrap_or(order.len());
        order.insert((at + usize::from(after)).min(order.len()), id);
        for (position, id) in order.into_iter().enumerate() {
            if let Some(note) = notes.iter().find(|n| n.id == id) {
                let old_position = app.feat.notes.entries.get(&id).map_or(note.position, |d| d.position);
                if old_position == position as i64 {
                    continue;
                }
                super::observe_ref(app, note);
                let d = app.feat.notes.entries.get_mut(&id).unwrap();
                if d.position == position as i64 {
                    continue;
                }
                d.position = position as i64;
                d.edit(std::time::Instant::now());
                d.flush = true;
            }
        }
    }
}

pub fn timeline_list(app: &mut App, ui: &mut egui::Ui, project: ProjectId) {
    use crate::theme::{self, c, font};
    ui.spacing_mut().item_spacing.y = 4.0;
    crate::views::history::fmt::label(ui, "노트");
    let q = project_list(app, project);
    if let Some(notes) = q.data {
        let mut notes: Vec<_> = notes.iter().collect();
        notes.sort_by_key(|n| std::cmp::Reverse(n.updated_at));
        if notes.is_empty() {
            ui.label(egui::RichText::new("다음에 이어갈 내용을 노트로 남겨 보세요.").font(font(12.5)).color(c::TEXT_3));
        }
        for note in notes.iter().take(5) {
            // One row per note: title, then when it was edited, with 열기 at the right edge.
            ui.horizontal(|ui| {
                let ago = crate::shell::data::ago(note.updated_at);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if theme::link_button(ui, "열기").clicked() {
                        open(app, note.id);
                    }
                    ui.label(egui::RichText::new(ago).font(font(11.5)).color(c::TEXT_3));
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        let title = ui.add(
                            egui::Label::new(egui::RichText::new(&note.title).font(font(12.5)).color(c::TEXT))
                                .truncate()
                                .sense(egui::Sense::click()),
                        );
                        if title.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            open(app, note.id);
                        }
                    });
                });
            });
        }
    }
    if theme::link_button(ui, "+ 새 노트").clicked() {
        create_for(app, project, None);
    }
}

pub(super) fn delete_dialog(app: &mut App, ctx: &egui::Context) {
    let Some(id) = app.feat.notes.delete else { return };
    let title = super::title(app, id);
    egui::Window::new("노트 삭제").id(egui::Id::unique("delete-note")).collapsible(false).resizable(false).show(
        ctx,
        |ui| {
            ui.label(format!("‘{title}’ 노트를 삭제할까요? 열린 노트 탭도 닫혀요."));
            if app.feat.notes.entries.get(&id).is_some_and(Draft::dirty) {
                ui.label("아직 저장하지 않은 내용도 함께 삭제해요.");
            }
            ui.horizontal(|ui| {
                if ui.add_enabled(!app.feat.notes.deleting, egui::Button::new("삭제")).clicked() {
                    app.feat.notes.deleting = true;
                    app.hub.call::<NotesDelete>(HostKey::Local, ById { id }, move |app, res| {
                        app.feat.notes.deleting = false;
                        match res {
                            Ok(()) => {
                                app.feat.notes.delete = None;
                                app.feat.notes.entries.remove(&id);
                                remove_tabs(&mut app.ui, id);
                                app.hub.invalidate(HostKey::Local, &[topic::NOTES]);
                            }
                            Err(e) => app.toast_error(&e.message),
                        }
                    });
                }
                if ui.button("취소").clicked() {
                    app.feat.notes.delete = None;
                }
            });
        },
    );
}

fn recovery_project(original: Option<ProjectId>, selected: Option<ProjectId>) -> Option<ProjectId> {
    original.or(selected)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recovered_global_copies_require_a_project_instead_of_reusing_the_singleton() {
        let project = Uuid::new_v4();
        assert_eq!(recovery_project(None, None), None);
        assert_eq!(recovery_project(None, Some(project)), Some(project));
        assert_eq!(recovery_project(Some(project), Some(Uuid::new_v4())), Some(project));
    }
}
