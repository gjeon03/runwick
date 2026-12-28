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

/// Gives tests a loaded note list without a host.
#[cfg(test)]
pub(crate) fn seed_list(app: &mut App, project: ProjectId, notes: Vec<Note>) {
    let versions = notes.iter().map(|n| (n.id, n.updated_at)).collect();
    notes.iter().for_each(|n| observe(app, n.clone()));
    app.feat.notes.lists.insert(project, CachedList { versions, data: std::sync::Arc::new(notes) });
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
            let at = app.ui.place_for(ws);
            if at == ws {
                crate::shell::actions::select_workspace(app, project, ws);
            }
            app.ui.open_tab(at, TabKind::Note { id });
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
    let at = app.ui.place_for(ws);
    if at == ws {
        crate::shell::actions::select_workspace(app, project, ws);
    }
    app.hub.call::<NotesCreate>(
        HostKey::Local,
        CreateNote { project_id: Some(project), title: "새 노트".into(), body: String::new() },
        move |app, res| match res {
            Ok(note) => {
                let id = note.id;
                observe(app, note);
                if app.ui.shown() == Some(at) {
                    if let Some(target) = target {
                        crate::shell::panes::place_kind(app, at, TabKind::Note { id }, target);
                    } else {
                        open(app, id);
                    }
                } else {
                    app.ui.ensure_tab(at, TabKind::Note { id });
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

/// Notes part of the tab bar's add menu: a new note, then the project's notes in sidebar order.
pub fn menu(app: &mut App, ui: &mut egui::Ui) {
    use crate::icons;
    use crate::shell::widgets;
    use crate::theme::{c, font};
    let Some(project) = app.ui.selected_project else { return };
    if widgets::menu_item(ui, icons::FILE_PLUS, "새 노트").clicked() {
        create(app);
    }
    widgets::menu_sep(ui);
    ui.label(egui::RichText::new("노트 열기").font(font(12.0)).color(c::text_3()));
    let q = project_list(app, project);
    let Some(notes) = q.data else {
        let text = q.error.map_or_else(|| "노트를 불러오고 있어요…".to_string(), |e| e.message);
        widgets::empty_note(ui, &text);
        return;
    };
    if notes.is_empty() {
        widgets::empty_note(ui, "아직 노트가 없어요");
        return;
    }
    let mut chosen = None;
    egui::ScrollArea::vertical().id_salt("tab-menu-notes").max_height(280.0).show(ui, |ui| {
        for note in super::model::ordered(&notes) {
            if widgets::menu_item_clipped(ui, icons::FILE_TEXT, &note.title).clicked() {
                chosen = Some(note.id);
            }
        }
    });
    if let Some(id) = chosen {
        open(app, id);
    }
}

pub fn show_sidebar(app: &mut App, ui: &mut egui::Ui) {
    use crate::shell::widgets;
    let Some(project) = app.ui.selected_project else {
        widgets::empty_note(ui, "프로젝트를 고르면 노트를 볼 수 있어요.");
        return;
    };
    let q = project_list(app, project);
    let mut reorder = None;
    match &q.data {
        Some(notes) => {
            let notes = super::model::ordered(notes);
            if notes.is_empty() {
                widgets::empty_note(ui, "아직 노트가 없어요. 다음 작업에 필요한 내용을 적어 보세요.");
            }
            for note in &notes {
                if let Some(drop) = note_row(app, ui, project, note) {
                    reorder = Some(drop);
                }
            }
        }
        None => {
            let text = q.error.as_ref().map(|e| e.message.clone()).unwrap_or_else(|| "노트를 불러오고 있어요…".into());
            widgets::empty_note(ui, &text);
        }
    }
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.add_space(2.0);
        let w = ui.available_width() - 2.0;
        if widgets::wide_pill(ui, Some(crate::icons::PLUS), "새 노트", w, 28.0).clicked() {
            create(app);
        }
    });
    let (Some((id, before, after)), Some(notes)) = (reorder, q.data) else { return };
    if q.loading || q.error.is_some() {
        app.toast_info("노트 목록을 불러온 뒤 순서를 바꿔 주세요");
        return;
    }
    let notes = super::model::ordered(&notes);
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

const ROW_HEIGHT: f32 = 44.0;
const PREVIEW_CHARS: usize = 120;

/// Title shown for a note; an emptied title still leaves something to click.
fn display_title(title: &str) -> &str {
    if title.trim().is_empty() { "제목 없음" } else { title }
}

/// First line with text, without Markdown heading, quote and list marks; bounded so a long
/// line is not laid out every frame.
fn preview(body: &str) -> String {
    let marks = |c: char| matches!(c, '#' | '>' | '-' | '*' | '+') || c.is_whitespace();
    match body.lines().map(|l| l.trim_start_matches(marks).trim_end()).find(|l| !l.is_empty()) {
        Some(line) => line.chars().take(PREVIEW_CHARS).collect(),
        None => "비어 있음".into(),
    }
}

/// One note in the session-row shape: icon, title, then the first body line and when it was
/// edited. Returns a reorder (dragged note, this note, drop below) when a note is dropped on it.
fn note_row(app: &mut App, ui: &mut egui::Ui, project: ProjectId, note: &Note) -> Option<(Uuid, Uuid, bool)> {
    use crate::shell::{data, widgets};
    use crate::theme::{c, font, icon_font};
    use egui::{Align2, Pos2, Rect, Vec2};
    let selected = app.ui.focused_tab().is_some_and(|t| t.kind == TabKind::Note { id: note.id });
    // Unsaved edits show right away; the saved list catches up after the autosave.
    let draft = app.feat.notes.entries.get(&note.id);
    let title = display_title(draft.map_or(&note.title, |d| &d.title)).to_owned();
    let first_line = preview(draft.map_or(&note.body, |d| &d.body));
    let edited = format!(" · {}", data::ago(note.updated_at));

    let resp = widgets::row(ui, ROW_HEIGHT, selected, &title).interact(egui::Sense::click_and_drag());
    let r = resp.rect;
    let icon = Rect::from_min_size(Pos2::new(r.left() + 8.0, r.top() + 7.0), Vec2::splat(20.0));
    let icon_color = if selected { c::text_strong() } else { c::text_2() };
    ui.painter().text(icon.center(), Align2::CENTER_CENTER, crate::icons::FILE_TEXT, icon_font(14.0), icon_color);
    let text_x = icon.right() + 8.0;
    let title_rect = Rect::from_min_max(Pos2::new(text_x, r.top() + 5.0), Pos2::new(r.right() - 8.0, r.top() + 24.0));
    let cut = widgets::paint_clipped(ui, title_rect, &title, font(13.0), c::text_strong(), true);
    let meta_rect = Rect::from_min_max(Pos2::new(text_x, r.top() + 23.0), Pos2::new(r.right() - 8.0, r.top() + 40.0));
    // The edit time stays whole; only the body line gives way.
    let edited_w = widgets::text_width(ui, &edited, font(11.5));
    let line_rect = meta_rect.with_max_x((meta_rect.right() - edited_w).max(meta_rect.left()));
    let mut job = egui::text::LayoutJob::simple_singleline(first_line, font(11.5), c::text_3());
    job.wrap = egui::text::TextWrapping::truncate_at_width(line_rect.width());
    let line = ui.painter().layout_job(job);
    let line_w = line.size().x;
    let y = line_rect.center().y - line.size().y / 2.0;
    ui.painter().with_clip_rect(line_rect.expand2(Vec2::new(0.0, 4.0))).galley(Pos2::new(text_x, y), line, c::text_3());
    let edited_rect = meta_rect.with_min_x(meta_rect.left() + line_w);
    widgets::paint_clipped(ui, edited_rect, &edited, font(11.5), c::text_3(), true);

    resp.dnd_set_drag_payload(Drag { project, id: note.id });
    let mut drop = None;
    if let Some(drag) = resp.dnd_hover_payload::<Drag>()
        && drag.project == project
        && drag.id != note.id
    {
        let below = ui.input(|i| i.pointer.interact_pos()).is_some_and(|p| p.y >= r.center().y);
        widgets::drop_line(ui, r, below);
        if resp.dnd_release_payload::<Drag>().is_some() {
            drop = Some((drag.id, note.id, below));
        }
    }
    if resp.clicked() {
        open_known(app, note.clone(), false);
    }
    if resp.double_clicked() {
        open_known(app, note.clone(), true);
    }
    resp.context_menu(|ui| {
        if widgets::menu_item(ui, crate::icons::PENCIL, "이름 바꾸기").clicked() {
            open_known(app, note.clone(), true);
        }
        widgets::menu_sep(ui);
        if widgets::menu_item_danger(ui, crate::icons::TRASH_2, "삭제…").clicked() {
            if !app.feat.notes.entries.contains_key(&note.id) {
                super::observe_ref(app, note);
            }
            app.feat.notes.delete = Some(note.id);
        }
    });
    let tip = format!("{title}\n눌러서 열고, 끌어서 순서를 바꿔요");
    if cut {
        resp.on_hover_text(tip)
    } else {
        resp.on_hover_text_at_pointer(tip)
    };
    drop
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
            ui.label(
                egui::RichText::new("다음에 이어갈 내용을 노트로 남겨 보세요.").font(font(12.5)).color(c::text_3()),
            );
        }
        for note in notes.iter().take(5) {
            // One row per note: title, then when it was edited, with 열기 at the right edge.
            ui.horizontal(|ui| {
                let ago = crate::shell::data::ago(note.updated_at);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if theme::link_button(ui, "열기").clicked() {
                        open(app, note.id);
                    }
                    ui.label(egui::RichText::new(ago).font(font(11.5)).color(c::text_3()));
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        let title = ui.add(
                            egui::Label::new(egui::RichText::new(&note.title).font(font(12.5)).color(c::text()))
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
    use crate::shell::modal::{dialog, dialog_title};
    use crate::theme::{self, c, font};
    let Some(id) = app.feat.notes.delete else { return };
    let title = super::title(app, id);
    let unsaved = app.feat.notes.entries.get(&id).is_some_and(Draft::dirty);
    let deleting = app.feat.notes.deleting;
    let (mut confirm, mut cancel) = (false, false);
    let ((), close) = dialog(ctx, "delete-note", 400.0, |ui| {
        dialog_title(ui, "노트를 삭제할까요?", Some(&format!("‘{title}’ 노트를 삭제해요. 열린 노트 탭도 닫혀요.")));
        if unsaved {
            ui.label(
                egui::RichText::new("아직 저장하지 않은 내용도 함께 삭제해요.").font(font(12.0)).color(c::yellow()),
            );
        }
        ui.add_space(8.0);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let label = if deleting { "삭제하는 중…" } else { "삭제" };
            if ui.add_enabled_ui(!deleting, |ui| theme::danger_button(ui, label)).inner.clicked() {
                confirm = true;
            }
            if ui.add_enabled_ui(!deleting, |ui| theme::secondary_button(ui, "취소")).inner.clicked() {
                cancel = true;
            }
        });
    });
    if deleting {
        return;
    }
    if confirm {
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
    } else if close || cancel {
        app.feat.notes.delete = None;
    }
}

fn recovery_project(original: Option<ProjectId>, selected: Option<ProjectId>) -> Option<ProjectId> {
    original.or(selected)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rows_preview_the_first_line_with_text_and_name_empty_parts() {
        assert_eq!(preview(""), "비어 있음");
        assert_eq!(preview("  \n\t\n"), "비어 있음");
        assert_eq!(preview("\n\n  ## 회의 메모  \n내용"), "회의 메모");
        assert_eq!(preview("- 배포 전 확인\n"), "배포 전 확인");
        assert_eq!(preview("> 인용\n"), "인용");
        assert_eq!(preview(&"가".repeat(500)).chars().count(), PREVIEW_CHARS);
        assert_eq!(display_title("  "), "제목 없음");
        assert_eq!(display_title("새 노트"), "새 노트");
    }

    #[test]
    fn recovered_global_copies_require_a_project_instead_of_reusing_the_singleton() {
        let project = Uuid::new_v4();
        assert_eq!(recovery_project(None, None), None);
        assert_eq!(recovery_project(None, Some(project)), Some(project));
        assert_eq!(recovery_project(Some(project), Some(Uuid::new_v4())), Some(project));
    }
}
