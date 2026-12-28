//! Drawing of an answer's blocks, each a label of its own so that a selection runs across them.
use super::{Block, Kind, Marker, Table};
use crate::icons;
use crate::theme::{self, c};
use egui::text::LayoutJob;
use egui::{Align2, CornerRadius, Frame, Galley, Label, Margin, Rect, Sense, Stroke, Ui, UiBuilder, Vec2, pos2, vec2};
use pulldown_cmark::Alignment;
use std::sync::Arc;

/// Room for the markers of a list.
const INDENT: f32 = 22.0;
/// Lists inside lists move in this far; deeper ones stay below the last.
const DEPTH: usize = 6;
/// Room around a table cell's text.
const CELL: Vec2 = vec2(10.0, 6.0);
/// How long a copy button says that it copied.
const COPIED: f64 = 1.5;
/// A column too long for its share wraps, but no narrower than this: then the table scrolls.
const COLUMN: f32 = 88.0;

pub(super) fn blocks(ui: &mut Ui, blocks: &[Block]) {
    ui.spacing_mut().item_spacing.y = 0.0;
    for (i, block) in blocks.iter().enumerate() {
        if i > 0 {
            ui.add_space(gap(&blocks[i - 1], block));
        }
        let room = ui.available_rect_before_wrap();
        let left = (INDENT * block.depth.min(DEPTH) as f32).min(room.width() / 2.0);
        let body = Rect::from_min_max(pos2(room.left() + left, room.top()), room.max);
        if let Kind::Text { marker: Some(m), .. } = &block.kind {
            marker(ui, m, body.min);
        }
        ui.scope_builder(UiBuilder::new().max_rect(body).id_salt(i), |ui| match &block.kind {
            Kind::Text { job, .. } => {
                ui.add(Label::new(job.clone()).selectable(true).wrap());
            }
            Kind::Code(job) => code(ui, job),
            Kind::Table(t) => table(ui, t),
            Kind::Quote(inner) => quote(ui, inner),
            Kind::Rule => {
                let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
                ui.painter().hline(rect.x_range(), rect.center().y, Stroke::new(1.0, c::line_strong()));
            }
        });
    }
}

fn gap(above: &Block, below: &Block) -> f32 {
    match (&above.kind, &below.kind) {
        (_, Kind::Text { heading: true, .. }) => 14.0,
        // Items of a list, and what stands below an item's text, keep together.
        (Kind::Text { marker: Some(_), .. }, Kind::Text { .. }) if below.depth > 0 => 4.0,
        (_, Kind::Text { marker: Some(_), .. }) if above.depth > 0 => 4.0,
        _ => 10.0,
    }
}

/// `marker` to the left of an item's text, which starts at `at`.
fn marker(ui: &mut Ui, marker: &Marker, at: egui::Pos2) {
    let (text, color) = match marker {
        Marker::Bullet => ("•".into(), c::text_3()),
        Marker::Number(n) => (format!("{n}."), c::text_2()),
        Marker::Task(done) => {
            let (icon, color) = if *done { (icons::SQUARE_CHECK, c::mint()) } else { (icons::SQUARE, c::text_3()) };
            let line = ui.fonts_mut(|f| f.row_height(&theme::font(14.0)));
            let center = at + vec2(-INDENT / 2.0 - 1.0, line / 2.0);
            ui.painter().text(center, Align2::CENTER_CENTER, icon, theme::icon_font(14.0), color);
            return;
        }
    };
    let galley = ui.painter().layout_no_wrap(text, theme::font(14.0), color);
    let rect = Align2::RIGHT_TOP.anchor_size(at - vec2(6.0, 0.0), galley.size());
    place(ui, rect, "marker", galley);
}

/// A selectable text in `rect`, which is not taken from the layout.
fn place(ui: &mut Ui, rect: Rect, salt: impl std::hash::Hash + std::fmt::Debug, galley: Arc<Galley>) {
    ui.new_child(UiBuilder::new().max_rect(rect).id_salt(salt)).add(Label::new(galley).selectable(true));
}

fn code(ui: &mut Ui, job: &Arc<LayoutJob>) {
    let drawn = Frame::new()
        .fill(c::panel())
        .stroke(Stroke::new(1.0, c::line()))
        .corner_radius(theme::size::RADIUS)
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            egui::ScrollArea::horizontal().auto_shrink([false, true]).show(ui, |ui| {
                ui.add(Label::new(job.clone()).selectable(true).extend());
            });
        });
    let corner = drawn.response.rect.right_top() + vec2(-4.0, 4.0);
    copy_button(ui, Align2::RIGHT_TOP.anchor_size(corner, Vec2::splat(22.0)), &job.text, "코드 복사");
}

/// A button in `rect`, which is not taken from the layout, that copies `text` and says so for a
/// moment.
pub(crate) fn copy_button(ui: &mut Ui, rect: Rect, text: &str, name: &str) {
    let id = ui.scope_id().with(("copy", rect.min.x as i32, text.len()));
    let response = ui.interact(rect, id, Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
    let now = ui.input(|i| i.time);
    if response.clicked() {
        ui.ctx().copy_text(text.to_string());
        ui.data_mut(|d| d.insert_temp(id, now));
    }
    let copied = ui.data(|d| d.get_temp::<f64>(id)).map(|at| now - at).filter(|t| (0.0..COPIED).contains(t));
    if let Some(since) = copied {
        ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(COPIED - since));
    }
    let hot = response.hovered() || response.has_focus();
    ui.painter().rect_filled(rect, CornerRadius::same(5), if hot { c::control_hover() } else { c::panel() });
    let (glyph, color) = match copied {
        Some(_) => (icons::CHECK, c::mint()),
        None => (icons::COPY, if hot { c::text() } else { c::text_3() }),
    };
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, glyph, theme::icon_font(12.0), color);
    theme::focus_ring(ui, &response, CornerRadius::same(5));
    crate::terminal::verify::target(name, rect);
    response.on_hover_text(if copied.is_some() { "복사했어요" } else { name });
}

fn quote(ui: &mut Ui, inner: &[Block]) {
    let drawn = Frame::new().inner_margin(Margin { left: 12, right: 0, top: 2, bottom: 2 }).show(ui, |ui| {
        ui.set_width(ui.available_width());
        blocks(ui, inner);
    });
    let bar = Rect::from_min_size(drawn.response.rect.min, vec2(3.0, drawn.response.rect.height()));
    ui.painter().rect_filled(bar, CornerRadius::same(2), c::line_strong());
}

fn table(ui: &mut Ui, table: &Table) {
    let columns = table.align.len();
    let mut natural = vec![0.0_f32; columns];
    for row in &table.rows {
        for (width, job) in natural.iter_mut().zip(row) {
            if !job.is_empty() {
                *width = width.max(lay_out(ui, job, f32::INFINITY).size().x.ceil());
            }
        }
    }
    let room = ui.available_width();
    let pad = CELL.x * 2.0 * columns as f32;
    let widths = share(&natural, room - pad);
    let width = widths.iter().sum::<f32>() + pad;
    if width > room + 0.5 {
        egui::ScrollArea::horizontal().auto_shrink([false, true]).show(ui, |ui| rows(ui, table, &widths, width));
    } else {
        rows(ui, table, &widths, width);
    }
}

fn rows(ui: &mut Ui, table: &Table, widths: &[f32], width: f32) {
    let mut whole = Rect::NOTHING;
    for (r, row) in table.rows.iter().enumerate() {
        let cells: Vec<Option<Arc<Galley>>> =
            row.iter().zip(widths).map(|(job, w)| (!job.is_empty()).then(|| lay_out(ui, job, *w))).collect();
        let line = ui.text_style_height(&egui::TextStyle::Body);
        let height = cells.iter().flatten().map(|g| g.size().y).fold(line, f32::max);
        let (rect, _) = ui.allocate_exact_size(vec2(width, height + CELL.y * 2.0), Sense::hover());
        if r == 0 {
            let top = CornerRadius { nw: theme::size::RADIUS, ne: theme::size::RADIUS, sw: 0, se: 0 };
            ui.painter().rect_filled(rect, top, c::panel_2());
        } else {
            ui.painter().hline(rect.x_range(), rect.top(), Stroke::new(1.0, c::line()));
        }
        let mut left = rect.left();
        for (column, (galley, w)) in cells.into_iter().zip(widths).enumerate() {
            if let Some(galley) = galley {
                let spare = (w - galley.size().x).max(0.0);
                let shift = match table.align[column] {
                    Alignment::Right => spare,
                    Alignment::Center => spare / 2.0,
                    Alignment::Left | Alignment::None => 0.0,
                };
                let at = Rect::from_min_size(pos2(left + CELL.x + shift, rect.top() + CELL.y), galley.size());
                place(ui, at, (r, column), galley);
            }
            left += w + CELL.x * 2.0;
        }
        whole = whole.union(rect);
    }
    let radius = CornerRadius::same(theme::size::RADIUS);
    ui.painter().rect_stroke(whole, radius, Stroke::new(1.0, c::line_strong()), egui::StrokeKind::Inside);
}

fn lay_out(ui: &Ui, job: &LayoutJob, width: f32) -> Arc<Galley> {
    let mut job = job.clone();
    job.wrap.max_width = width;
    ui.fonts_mut(|f| f.layout_job(job))
}

/// Widths for columns whose text needs `natural`, in `room`: short ones get all they need, the
/// others share the rest evenly, but none less than [`COLUMN`] if it needs that much.
fn share(natural: &[f32], room: f32) -> Vec<f32> {
    let mut order: Vec<usize> = (0..natural.len()).collect();
    order.sort_by(|a, b| natural[*a].total_cmp(&natural[*b]));
    let (mut widths, mut left) = (vec![0.0; natural.len()], room);
    for (done, column) in order.into_iter().enumerate() {
        let even = (left / (natural.len() - done) as f32).floor();
        widths[column] = natural[column].min(even.max(COLUMN));
        left -= widths[column];
    }
    widths
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_columns_keep_their_width_and_long_ones_share_the_rest() {
        assert_eq!(share(&[40.0, 100.0], 400.0), [40.0, 100.0], "everything fits");
        assert_eq!(share(&[900.0, 40.0, 900.0], 440.0), [200.0, 40.0, 200.0]);
        assert_eq!(share(&[900.0, 150.0], 400.0), [250.0, 150.0]);
        // Too narrow for all of them: readable columns, wider than the room.
        assert_eq!(share(&[900.0, 900.0, 30.0], 120.0), [COLUMN, COLUMN, 30.0]);
        assert!(share(&[], 100.0).is_empty());
    }
}
