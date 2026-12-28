//! One keyboard-accessible content picker shared by split controls and pane headers.

use super::{data, gather, modal, panes, tabs, widgets};
use crate::App;
use crate::icons;
use crate::state::{TabKind, WsKey};
use crate::theme::{self, c, font, icon_font};
use egui::{Align2, CornerRadius, Key, Modifiers, Pos2, Rect, Sense, Vec2};
use runwick_core::api::sessions::Tool;

pub(super) struct Picker {
    ws: WsKey,
    target: panes::Target,
    mode: Mode,
    selected: usize,
    return_focus: Option<egui::Id>,
}

const OTHER_SESSION: &str = "다른 세션 고르기…";

enum Mode {
    Targets,
    Notes,
    File { focus: bool, search: Box<crate::views::files::FilePicker> },
    Cli(Tool),
}

pub(super) fn open(app: &mut App, ws: WsKey, target: panes::Target) {
    let return_focus = app.shell.center.ctx().and_then(|ctx| ctx.memory(|m| m.focused()));
    app.shell.center.picker = Some(Picker { ws, target, mode: Mode::Targets, selected: 0, return_focus });
}

pub(super) fn show(app: &mut App, ctx: &egui::Context) {
    let Some(mut picker) = app.shell.center.picker.take() else { return };
    let set_key = picker.ws;
    let target = picker.target;
    if app.ui.shown() != Some(set_key) {
        return;
    }
    let gathering = set_key == WsKey::GATHER;
    // New work and files belong to the workspace of the focused pane.
    let Some(ws) = app.ui.selected_ws else { return };
    if let Mode::Cli(tool) = picker.mode {
        if modal::show_session_chooser(app, ctx, ws, Some((target, tool))) {
            app.shell.center.picker = Some(picker);
        } else if let Some(id) = picker.return_focus {
            ctx.memory_mut(|m| m.request_focus(id));
        }
        return;
    }
    let set = app.ui.tabset(&set_key).cloned().unwrap_or_default();
    let current = set.pane_tab(target.pane());
    let choices: Vec<_> = set.tabs.iter().filter(|tab| Some(tab.id) != current).collect();

    let sessions = tabs::session_map(app, set_key);
    let lines = data::tool_lines(app, ws.host, true);
    let default_tool = app
        .shell
        .modal
        .last_tool
        .filter(|t| lines.iter().any(|(tool, line, _)| tool == t && line.startable))
        .or_else(|| lines.iter().find(|(_, line, _)| line.startable).map(|(tool, _, _)| *tool))
        .unwrap_or(Tool::Shell);
    let note_list = app.ui.selected_project.and_then(|p| crate::views::notes::project_list(app, p).data);
    let targets = matches!(picker.mode, Mode::Targets);
    let choosing_notes = matches!(picker.mode, Mode::Notes);
    let count = if choosing_notes {
        1 + note_list.as_ref().map_or(0, |n| n.len())
    } else {
        choices.len() + 3 + usize::from(gathering)
    };
    let selecting = targets || choosing_notes;
    let (down, up, enter, escape) = if app.shell.keys.composing {
        (false, false, false, false)
    } else {
        ctx.input_mut(|i| {
            let down = selecting
                && (i.consume_key(Modifiers::NONE, Key::ArrowDown) || i.consume_key(Modifiers::NONE, Key::ArrowRight));
            let up = selecting
                && (i.consume_key(Modifiers::NONE, Key::ArrowUp) || i.consume_key(Modifiers::NONE, Key::ArrowLeft));
            (
                down,
                up,
                selecting && i.consume_key(Modifiers::NONE, Key::Enter),
                i.consume_key(Modifiers::NONE, Key::Escape),
            )
        })
    };
    picker.selected = next_selection(picker.selected, count, down, up);
    let mut activate = enter.then_some(picker.selected);
    let mut file = None;
    let mut note = None;
    let mut new_note = false;
    let mut next_mode = None;
    let mut cancel = escape;
    let ((), close) = modal::dialog(ctx, "split-target", 380.0, |ui| {
        modal::dialog_title(ui, "열 것 고르기", Some(target.description()));
        if matches!(picker.mode, Mode::Notes) {
            if widgets::menu_item(ui, icons::ARROW_LEFT, "목록으로 돌아가기").clicked() {
                next_mode = Some(Mode::Targets);
            }
            if target_row(ui, &tabs::Mark::Icon(icons::PLUS), "+ 새 노트", picker.selected == 0).clicked() {
                new_note = true;
            }
            egui::ScrollArea::vertical()
                .id_salt("split-notes")
                .max_height((ctx.content_rect().height() - 230.0).clamp(80.0, 300.0))
                .show(ui, |ui| {
                    if let Some(notes) = &note_list {
                        for (index, n) in notes.iter().enumerate() {
                            let response = target_row(
                                ui,
                                &tabs::Mark::Icon(icons::FILE_TEXT),
                                &n.title,
                                picker.selected == index + 1,
                            );
                            if (up || down) && picker.selected == index + 1 {
                                response.scroll_to_me(None);
                            }
                            if response.clicked() {
                                note = Some(n.id);
                            }
                        }
                        if notes.is_empty() {
                            widgets::empty_note(ui, "아직 노트가 없어요. 새 노트를 만들어 보세요.");
                        }
                    }
                });
        } else if let Mode::File { focus, search } = &mut picker.mode {
            if widgets::menu_item(ui, icons::ARROW_LEFT, "목록으로 돌아가기").clicked() {
                next_mode = Some(Mode::Targets);
            }
            file = crate::views::files::pick_file(app, ui, ws, search, std::mem::take(focus));
        } else {
            if target_row(ui, &tabs::Mark::Icon(icons::PLUS), "새 CLI", picker.selected == 0).clicked() {
                activate = Some(0);
            }
            ui.separator();
            ui.label(egui::RichText::new("열린 탭").font(font(12.0)).color(c::text_3()));
            egui::ScrollArea::vertical().max_height((ctx.content_rect().height() - 270.0).clamp(80.0, 280.0)).show(
                ui,
                |ui| {
                    for (index, tab) in choices.iter().enumerate() {
                        let look = tabs::look_in(app, set_key, tab, &sessions);
                        let response = target_row(ui, &look.mark, &look.title, picker.selected == index + 1)
                            .on_hover_text(&look.tip);
                        if (up || down) && picker.selected == index + 1 {
                            response.scroll_to_me(None);
                        }
                        if response.clicked() {
                            activate = Some(index + 1);
                        }
                    }
                    if choices.is_empty() {
                        widgets::empty_note(ui, "다른 열린 탭이 없어요");
                    }
                },
            );
            ui.separator();
            if gathering
                && target_row(ui, &tabs::Mark::Icon(icons::LAYERS), OTHER_SESSION, picker.selected == count - 3)
                    .clicked()
            {
                activate = Some(count - 3);
            }
            if target_row(ui, &tabs::Mark::Icon(icons::FILE_TEXT), "노트", picker.selected == count - 2).clicked() {
                activate = Some(count - 2);
            }
            if target_row(ui, &tabs::Mark::Icon(icons::FOLDER_OPEN), "파일 열기…", picker.selected == count - 1)
                .clicked()
            {
                activate = Some(count - 1);
            }
            ui.label(egui::RichText::new("↑↓ 이동 · Enter 열기 · Esc 취소").font(font(11.5)).color(c::text_3()));
        }
        if theme::secondary_button(ui, "취소").clicked() {
            cancel = true;
        }
    });
    if cancel || (close && !app.shell.keys.composing) {
        if let Some(id) = picker.return_focus {
            ctx.memory_mut(|m| m.request_focus(id));
        }
        return;
    }
    if choosing_notes && let Some(index) = activate.take() {
        if index == 0 {
            new_note = true;
        } else {
            note = note_list.as_ref().and_then(|ns| ns.get(index - 1)).map(|n| n.id);
        }
    }
    if let Some(id) = note {
        panes::place_kind(app, set_key, TabKind::Note { id }, target);
        return;
    }
    if new_note && let Some(project) = app.ui.selected_project {
        crate::views::notes::create_in_pane(app, project, target);
        return;
    }
    if let Some(path) = file {
        if panes::place_kind(app, set_key, TabKind::Doc { ws, path: path.clone() }, target) {
            crate::views::docs::focus_editor(app, ws, &path);
        }
        return;
    }
    if let Some(index) = activate {
        if index == 0 {
            next_mode = Some(Mode::Cli(default_tool));
        } else if let Some(tab) = choices.get(index - 1) {
            panes::place_tab(app, set_key, tab.id, target);
            return;
        } else if gathering && index == count - 3 {
            gather::choose(app, Some(target));
            return;
        } else if index == count - 2 {
            next_mode = Some(Mode::Notes);
        } else {
            next_mode = Some(Mode::File { focus: true, search: Box::default() });
        }
    }
    if let Some(mode) = next_mode {
        picker.mode = mode;
        picker.selected = 0;
    }
    app.shell.center.picker = Some(picker);
}

fn next_selection(selected: usize, count: usize, down: bool, up: bool) -> usize {
    let selected = selected.min(count.saturating_sub(1));
    if count == 0 {
        return 0;
    }
    if down {
        (selected + 1) % count
    } else if up {
        (selected + count - 1) % count
    } else {
        selected
    }
}

pub(super) fn target_row(ui: &mut egui::Ui, mark: &tabs::Mark, title: &str, selected: bool) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 30.0), Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), title));
    if selected || response.hovered() || response.has_focus() {
        ui.painter().rect_filled(rect, CornerRadius::same(5), c::control());
    }
    let badge = Rect::from_center_size(Pos2::new(rect.left() + 16.0, rect.center().y), Vec2::new(20.0, 18.0));
    paint_mark(ui, badge, mark);
    widgets::paint_clipped(
        ui,
        Rect::from_min_max(Pos2::new(badge.right() + 8.0, rect.top()), rect.max),
        title,
        font(12.5),
        c::text_strong(),
        true,
    );
    theme::focus_ring(ui, &response, CornerRadius::same(5));
    crate::terminal::verify::target(title, rect);
    response
}

pub(super) fn paint_mark(ui: &egui::Ui, badge: Rect, mark: &tabs::Mark) {
    match mark {
        tabs::Mark::Tool(tool) => theme::paint_tool_badge(ui.painter(), badge, *tool, c::control()),
        tabs::Mark::Icon(icon) => {
            ui.painter().text(badge.center(), Align2::CENTER_CENTER, *icon, icon_font(12.0), c::text_2());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::next_selection;

    #[test]
    fn picker_starts_at_new_cli_and_arrows_wrap_all_choices() {
        assert_eq!(next_selection(0, 5, false, false), 0);
        assert_eq!(next_selection(0, 5, true, false), 1);
        assert_eq!(next_selection(0, 5, false, true), 4);
        assert_eq!(next_selection(4, 5, true, false), 0);
        assert_eq!(next_selection(9, 2, false, false), 1);
    }
}
