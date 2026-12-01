use crate::App;
use crate::shell::tabs;
use crate::state::WsKey;
use crate::state::layout::{DropSource, DropZone, PaneId};
use crate::theme::{c, font};
use egui::{Align2, CornerRadius, Rect, Stroke, StrokeKind, Vec2};

#[derive(Clone, Copy)]
pub(super) struct PaneDrag {
    pub ws: WsKey,
    pub pane: PaneId,
}

/// Both drag sources share hit testing, staging, preview and release.
pub(super) fn show(app: &mut App, ui: &mut egui::Ui, ws: WsKey, body: Rect, rects: &[(PaneId, Rect)]) {
    let source = egui::DragAndDrop::payload::<tabs::TabDrag>(ui.ctx())
        .filter(|drag| drag.ws == ws)
        .map(|drag| DropSource::Tab(drag.id))
        .or_else(|| {
            egui::DragAndDrop::payload::<PaneDrag>(ui.ctx())
                .filter(|drag| drag.ws == ws)
                .map(|drag| DropSource::Pane(drag.pane))
        });
    let Some(source) = source else { return };
    if app.ui.modal.is_some() || app.ui.palette_open || app.shell.center.picker.is_some() {
        egui::DragAndDrop::clear_payload(ui.ctx());
        return;
    }
    let Some(pos) =
        ui.input(|i| i.pointer.interact_pos()).filter(|p| ui.rect_contains_pointer(body) && body.contains(*p))
    else {
        return;
    };
    let Some((pane, rect)) = rects.iter().find(|(_, rect)| rect.contains(pos)) else { return };
    let Some(zone) = DropZone::at(*rect, pos) else { return };
    let set = app.ui.tabset(&ws).expect("rendered workspace");
    let self_drop = match source {
        DropSource::Pane(id) => id == *pane,
        DropSource::Tab(id) => set.pane_tab(*pane) == Some(id),
    };
    if self_drop {
        return;
    }
    let staged = set.dropped(source, *pane, zone, body, app.shell.center.minimum);
    let preview = staged
        .as_ref()
        .filter(|_| matches!(zone, DropZone::Edge(_)))
        .and_then(|next| next.geometry(body, app.shell.center.minimum).pane(next.focused_pane?))
        .unwrap_or_else(|| zone.preview(*rect));
    let enabled = staged.is_some();
    paint_preview(ui, preview, if enabled { zone.label() } else { "칸이 너무 작아요" }, enabled);
    if ui.input(|i| i.pointer.primary_released()) {
        if let Some(staged) = staged {
            *app.ui.tabset_mut(&ws) = staged;
        }
        egui::DragAndDrop::clear_payload(ui.ctx());
    }
}

fn paint_preview(ui: &egui::Ui, rect: Rect, label: &str, enabled: bool) {
    let accent = if enabled { c::EMBER } else { ui.visuals().weak_text_color() };
    let painter = ui.painter_at(rect.intersect(ui.clip_rect()));
    painter.rect_filled(rect, CornerRadius::ZERO, accent.gamma_multiply(0.16));
    painter.rect_stroke(rect.shrink(2.0), CornerRadius::same(4), Stroke::new(2.0, accent), StrokeKind::Inside);
    let galley = painter.layout_no_wrap(label.to_owned(), font(13.0), ui.visuals().text_color());
    let label_rect = Rect::from_center_size(rect.center(), galley.size() + Vec2::new(18.0, 12.0));
    painter.rect_filled(label_rect, CornerRadius::same(5), ui.visuals().window_fill());
    painter.text(label_rect.center(), Align2::CENTER_CENTER, label, font(13.0), ui.visuals().text_color());
}
