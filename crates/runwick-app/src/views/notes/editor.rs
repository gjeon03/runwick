use super::{model::DEBOUNCE, target};
use crate::theme::c;
use crate::{App, theme};
use chrono::Timelike;
use std::time::Instant;
use uuid::Uuid;

pub(super) fn show(app: &mut App, ui: &mut egui::Ui, id: Uuid) {
    let text = app.feat.notes.entries[&id].send_text();
    let scope = app.feat.notes.entries[&id].base.project_id;
    let in_project = scope.is_none() || scope == app.ui.selected_project;
    let target = if in_project { target::resolve(app, &text) } else { None };
    let composing = app.shell.keys.composing;
    let mut send = false;
    let mut changed = false;
    egui::Frame::new().inner_margin(egui::Margin::same(12)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let d = app.feat.notes.entries.get_mut(&id).unwrap();
        let title = ui.add(
            egui::TextEdit::singleline(&mut d.title)
                .font(theme::semibold(16.0))
                .desired_width(f32::INFINITY)
                .hint_text("노트 제목"),
        );
        if std::mem::take(&mut d.focus_title) {
            title.request_focus();
        }
        changed |= title.changed();
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut d.preview, false, "편집");
            ui.selectable_value(&mut d.preview, true, "미리보기");
            if ui.button("복사").on_hover_text("제목과 내용을 모두 복사해요").clicked() {
                ui.ctx().copy_text(d.whole_text());
            }
            let tip = target.as_ref().map(|t| t.label.as_str()).unwrap_or("보낼 CLI가 없어요");
            send |= ui
                .add_enabled(target.is_some(), egui::Button::new("CLI에 보내기"))
                .on_hover_text(format!("{tip} · ⌘Enter · 내용을 확인한 뒤 Enter를 눌러 주세요"))
                .on_disabled_hover_text("보낼 CLI가 없어요. 실행과 입력 권한, 여러 줄 붙여넣기 지원을 확인해 주세요")
                .clicked();
        });
        if d.conflict.is_some() {
            ui.colored_label(c::yellow(), "다른 창에서 이 노트를 바꿨어요. 어느 내용을 사용할지 골라 주세요.");
            ui.horizontal_wrapped(|ui| {
                if ui.button("내 내용으로 저장").clicked() {
                    d.keep_mine();
                }
                if ui.button("바뀐 내용 불러오기").clicked()
                    && let Some(mine) = d.load_current()
                {
                    ui.ctx().copy_text(mine);
                    d.notice = Some("내 초안을 클립보드에 복사하고 바뀐 내용을 불러왔어요".into());
                }
            });
        }
        if let Some(error) = d.error.clone() {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(c::yellow(), error);
                if d.dirty() && !d.deleted && ui.button("다시 시도").clicked() {
                    d.error = None;
                    d.flush = true;
                }
            });
        } else {
            let status = if d.saving.is_some() || d.dirty() {
                "저장 중…".to_owned()
            } else {
                let time = d.base.updated_at.with_timezone(&chrono::Local);
                let hour = time.hour();
                format!(
                    "저장됨 {} {}:{:02}",
                    if hour < 12 { "오전" } else { "오후" },
                    if hour.is_multiple_of(12) { 12 } else { hour % 12 },
                    time.minute()
                )
            };
            ui.label(egui::RichText::new(status).font(theme::font(11.5)).color(c::text_3()));
        }
        if let Some(notice) = &d.notice {
            ui.small(notice);
        }
        ui.separator();
        let editor_id = ui.make_persistent_id(("note-body", id));
        if !d.preview && !composing && ui.ctx().memory(|m| m.has_focus(editor_id)) {
            send |= crate::shell::keys::take(ui.ctx(), egui::Modifiers::COMMAND, egui::Key::Enter);
        }
        if d.preview {
            egui::ScrollArea::vertical().id_salt(("note-preview", id)).auto_shrink([false, false]).show(ui, |ui| {
                let text = crate::views::docs::editor::strip_images(&d.body);
                egui_commonmark::CommonMarkViewer::new().max_image_width(Some(640)).show(
                    ui,
                    &mut app.feat.notes.md,
                    &text,
                );
            });
        } else {
            let size = ui.available_size();
            egui::ScrollArea::vertical().id_salt(("note-edit", id)).auto_shrink([false, false]).show(ui, |ui| {
                let mut layouter = |ui: &egui::Ui, text: &dyn egui::TextBuffer, width: f32| {
                    let mut job = egui::text::LayoutJob::single_section(
                        text.as_str().to_string(),
                        egui::TextFormat {
                            font_id: theme::mono(13.0),
                            color: c::text(),
                            line_height: Some(22.0),
                            ..Default::default()
                        },
                    );
                    job.wrap.max_width = width;
                    ui.fonts_mut(|f| f.layout_job(job))
                };
                let out = egui::TextEdit::multiline(&mut d.body)
                    .id(editor_id)
                    .font(theme::mono(13.0))
                    .desired_width(f32::INFINITY)
                    .min_size(egui::vec2(size.x, size.y.max(22.0)))
                    .lock_focus(true)
                    .hint_text("잊지 않을 내용을 적어 두세요. 자동으로 저장해요.")
                    .layouter(&mut layouter)
                    .show(ui);
                changed |= out.response.changed();
                if let Some(range) = out.cursor_range {
                    let r = range.as_sorted_char_range();
                    d.selection = Some(r.start.0..r.end.0);
                }
            });
        }
        if changed {
            d.edit(Instant::now());
            ui.ctx().request_repaint_after(DEBOUNCE);
        }
    });
    if send && in_project {
        let text = app.feat.notes.entries[&id].send_text();
        if let Some(target) = target::resolve(app, &text) {
            target::send(app, ui.ctx(), target, &text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compact_panel_keeps_note_controls_in_view() {
        let ctx = egui::Context::default();
        let mut app = App::offline(&ctx);
        let now = runwick_core::now();
        let id = Uuid::new_v4();
        let note = runwick_core::api::notes::Note {
            id,
            project_id: None,
            title: "빠른 메모".into(),
            body: "한글과 Markdown\n두 번째 줄".into(),
            position: 0,
            created_at: now,
            updated_at: now,
        };
        app.feat.notes.entries.insert(id, super::super::Draft::new(note));
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(320.0, 400.0));
        for _ in 0..2 {
            let mut output = ctx
                .run_ui(egui::RawInput { screen_rect: Some(rect), ..Default::default() }, |ui| show(&mut app, ui, id));
            output.textures_delta.clear();
            let mut labels = Vec::new();
            fn scan(shape: &egui::Shape, labels: &mut Vec<(String, egui::Rect)>) {
                match shape {
                    egui::Shape::Text(t) => {
                        labels.push((t.galley.text().to_string(), egui::Rect::from_min_size(t.pos, t.galley.size())))
                    }
                    egui::Shape::Vec(v) => {
                        for s in v {
                            scan(s, labels);
                        }
                    }
                    _ => {}
                }
            }
            for shape in output.shapes {
                scan(&shape.shape, &mut labels);
            }
            for name in ["편집", "미리보기", "복사", "CLI에 보내기"] {
                let (_, control) = labels.iter().find(|(s, _)| s == name).unwrap_or_else(|| panic!("missing {name}"));
                assert!(rect.contains_rect(*control), "{name} is clipped: {control:?}");
            }
        }
    }
}
