//! Drawing and hit testing for pane geometry. Tree edits live in the state model.

use super::{HEADER, Target, attention::Attention, drag};
use crate::App;
use crate::icons;
use crate::shell::{session_bar, split_picker, tabs, widgets};
use crate::state::TabKind;
use crate::state::layout::{Axis, PaneId};
use crate::state::{Tab, WsKey};
use crate::theme::{c, font, size, ty};
use crate::views::assistant::chat;
use crate::views::collab::split_ask;
use egui::{CornerRadius, Pos2, Rect, Stroke, UiBuilder, Vec2};

fn pane(app: &mut App, ui: &mut egui::Ui, ws: WsKey, mut rect: Rect, tab: Tab, idx: PaneId) {
    let split = app.ui.tabset(&ws).is_some_and(|s| s.pane_count() > 1);
    let pane_rect = rect;
    if !app.shell.center.resizing
        && ui.rect_contains_pointer(rect)
        && ui.input(|i| {
            i.pointer.any_pressed() && (!split || i.pointer.interact_pos().is_some_and(|p| p.y >= rect.top() + HEADER))
        })
    {
        app.ui.tabset_mut(&ws).focused_pane = Some(idx);
        app.shell.center.focused_tab = Some((ws, tab.id));
        // Let the content handle the click, preserving the editor's chosen cursor position.
        app.shell.center.focus_content = false;
    }
    if split {
        pane_header(app, ui, ws, &mut rect, &tab, idx);
    }
    let term = match tab.kind {
        TabKind::Terminal { host, session } => Some((host, session)),
        _ => None,
    };
    let asks = term.is_some_and(|(host, session)| split_ask::of(app, host, session).is_some());
    let content = if term.is_some() {
        let below = size::SESSION_BAR + if asks { split_ask::HEIGHT } else { 0.0 };
        Rect::from_min_max(rect.min, Pos2::new(rect.right(), rect.bottom() - below))
    } else {
        rect
    };
    let bg = if term.is_some() { c::TERMINAL } else { c::DOC };
    ui.painter().rect_filled(content, CornerRadius::ZERO, bg);
    let mut child = ui.new_child(
        UiBuilder::new().max_rect(content).id_salt(("pane", tab.id)).layout(egui::Layout::top_down(egui::Align::Min)),
    );
    child.set_clip_rect(content.intersect(ui.clip_rect()));
    if let Some((host, session)) = term
        && app.ui.tabset(&ws).is_some_and(|s| s.focused_tab() != Some(tab.id))
    {
        crate::terminal::unfocus(app, host, session);
    }
    if let Some((host, session)) = term
        && app.ui.tabset(&ws).is_some_and(|s| s.focused_tab() == Some(tab.id))
        && (app.shell.center.focus_content || child.memory(|m| m.focused().is_none()))
        && app.ui.modal.is_none()
        && !app.ui.palette_open
        && app.shell.center.picker.is_none()
    {
        if chat::in_pane(app, host, session) {
            // The box looks after the keyboard itself once it has it.
            if app.shell.center.focus_content {
                chat::focus(app, session);
            }
        } else {
            let scope = match host {
                crate::client::HostKey::Local => child.scope_id(),
                crate::client::HostKey::Device(_) => child.scope_id().with(("remote-term", session)),
            };
            child.memory_mut(|m| m.request_focus(scope.with(("terminal", host, session))));
        }
    }
    if let TabKind::Doc { ws: doc_ws, path } = &tab.kind
        && app.shell.center.focus_content
        && app.ui.tabset(&ws).is_some_and(|s| s.focused_tab() == Some(tab.id))
        && app.ui.modal.is_none()
        && !app.ui.palette_open
        && app.shell.center.picker.is_none()
    {
        crate::views::docs::focus_editor(app, *doc_ws, path);
    }
    crate::views::show_tab(app, &mut child, ws, &tab);
    if let Some((host, session)) = term {
        let bar = Rect::from_min_max(Pos2::new(rect.left(), rect.bottom() - size::SESSION_BAR), rect.max);
        if asks {
            let ask = Rect::from_min_max(Pos2::new(rect.left(), content.bottom()), Pos2::new(rect.right(), bar.top()));
            ui.scope_builder(UiBuilder::new().max_rect(ask).id_salt(("split-ask", tab.id)), |ui| {
                split_ask::show(app, ui, host, session)
            });
        }
        ui.scope_builder(UiBuilder::new().max_rect(bar).id_salt(("bar", tab.id)), |ui| {
            session_bar::show(app, ui, ws, host, session, tab.id)
        });
    }
    if let Some(focused) = ui.memory(|m| m.focused()).and_then(|id| ui.ctx().read_response(id))
        && focused.layer_id == ui.layer_id()
        && pane_rect.contains(focused.rect.center())
    {
        app.ui.tabset_mut(&ws).focused_pane = Some(idx);
        app.shell.center.focused_tab = Some((ws, tab.id));
    }
}

fn pane_header(app: &mut App, ui: &mut egui::Ui, ws: WsKey, body: &mut Rect, tab: &Tab, pane: PaneId) {
    let header = Rect::from_min_size(body.min, Vec2::new(body.width(), HEADER));
    body.min.y += HEADER;
    let set = app.ui.tabset(&ws).cloned().unwrap_or_default();
    let focused = set.focused_pane == Some(pane);
    let sessions = tabs::session_map(app, ws);
    let look = tabs::look_in(app, ws, tab, &sessions);
    ui.painter().rect_filled(header, CornerRadius::ZERO, if focused { c::CONTROL } else { c::NAV });
    ui.painter().hline(
        header.x_range(),
        header.bottom() - 1.0,
        Stroke::new(if focused { 2.0 } else { 1.0 }, if focused { c::EMBER } else { c::LINE }),
    );
    let badge = Rect::from_center_size(Pos2::new(header.left() + 18.0, header.center().y), Vec2::new(20.0, 18.0));
    split_picker::paint_mark(ui, badge, &look.mark);
    let controls_w = widgets::text_width(ui, "바꾸기", font(ty::SMALL)) + 20.0 + 4.0 + 24.0 + 4.0 + 24.0 + 8.0;
    let title = Rect::from_min_max(
        Pos2::new(badge.right() + 6.0, header.top()),
        Pos2::new(header.right() - controls_w - 6.0, header.bottom()),
    );
    widgets::paint_clipped(
        ui,
        title,
        &if set.zoomed { format!("확대 중 · {}", look.title) } else { look.title },
        font(12.0),
        if focused { c::TEXT_STRONG } else { c::TEXT_2 },
        true,
    );
    let controls = Rect::from_min_size(
        Pos2::new(header.right() - controls_w, header.center().y - 12.0),
        Vec2::new(controls_w, 24.0),
    );
    let drag_rect = Rect::from_min_max(header.min, Pos2::new(controls.left() - 4.0, header.bottom()));
    let response = ui.interact(drag_rect, ui.scope_id().with(("pane-drag", ws, pane)), egui::Sense::click_and_drag());
    response.dnd_set_drag_payload(drag::PaneDrag { ws, pane });
    if response.clicked() {
        app.ui.tabset_mut(&ws).focused_pane = Some(pane);
        app.shell.center.focused_tab = Some((ws, tab.id));
        app.shell.center.focus_content = true;
        ui.memory_mut(|memory| memory.request_focus(egui::Id::unique("center-pane-focus")));
    }
    response.on_hover_text("끌어서 칸 이동 · 누르면 이 칸 선택");
    ui.scope_builder(
        UiBuilder::new()
            .max_rect(controls)
            .id_salt(("pane-header", pane))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
        |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            if widgets::pill_button(ui, None, "바꾸기", 24.0, c::CONTROL).clicked() {
                // What is offered belongs to the workspace of the focused pane.
                app.ui.tabset_mut(&ws).focused_pane = Some(pane);
                split_picker::open(app, ws, Target::Replace(pane));
            }
            let zoom_tip = if set.zoomed {
                "축소해서 모든 칸 보기 (⌘⇧Enter)"
            } else {
                "이 칸 확대 (⌘⇧Enter)"
            };
            let zoom_icon = if set.zoomed { icons::MINIMIZE_2 } else { icons::MAXIMIZE_2 };
            if widgets::icon_btn(ui, zoom_icon, zoom_tip, 24.0, 24.0, 12.0).clicked() {
                let set = app.ui.tabset_mut(&ws);
                set.focused_pane = Some(pane);
                set.zoomed = !set.zoomed;
            }
            if widgets::icon_btn(ui, icons::X, "이 칸 닫기 — 탭은 유지돼요", 24.0, 24.0, 12.0).clicked() {
                app.ui.tabset_mut(&ws).close_pane(pane);
            }
        },
    );
}

pub(crate) fn show(app: &mut App, ui: &mut egui::Ui, ws: WsKey, body: Rect) {
    let min = app.shell.center.minimum;
    let set = app.ui.tabset(&ws).cloned().unwrap_or_default();
    let hidden = !set.fits(body, min);
    let single = hidden || set.zoomed;
    let groups = crate::views::activity::session_groups(app);
    let attention = Attention::decide(&set, &groups, single);
    let mut content = body;
    app.shell.center.pane_band_height = 0.0;
    if (hidden && set.pane_count() > 1) || attention.hidden.is_some() {
        let strip = Rect::from_min_size(body.min, Vec2::new(body.width(), 28.0));
        content.min.y += strip.height();
        app.shell.center.pane_band_height = strip.height();
        ui.painter().rect_filled(strip, CornerRadius::ZERO, c::PANEL);
        ui.scope_builder(
            UiBuilder::new()
                .max_rect(strip.shrink2(Vec2::new(8.0, 2.0)))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
            |ui| {
                ui.label(
                    egui::RichText::new(if attention.hidden.is_some() {
                        "확인이 필요한 칸이 있어요".into()
                    } else {
                        format!("다른 칸 {}개가 숨겨져 있어요", set.pane_count() - 1)
                    })
                    .font(font(11.5))
                    .color(if attention.hidden.is_some() { c::YELLOW } else { c::TEXT_2 }),
                );
                let label = if attention.hidden.is_some() { "확인" } else { "다음 칸 보기" };
                if widgets::pill_button(ui, Some(icons::ARROW_RIGHT), label, 24.0, c::CONTROL).clicked() {
                    if let Some(pane) = attention.hidden {
                        app.ui.tabset_mut(&ws).focused_pane = Some(pane);
                    } else {
                        app.ui.tabset_mut(&ws).focus_next(false);
                    }
                }
            },
        );
    }
    let set = app.ui.tabset(&ws).cloned().unwrap_or_default();
    let attention = Attention::decide(&set, &groups, single);
    let geometry = set.geometry(body, min);
    let rects = if single {
        set.focused_pane.map(|id| vec![(id, content)]).unwrap_or_default()
    } else {
        geometry.panes.clone()
    };
    // Suppress PTY resizes on the press frame as well as during a recognized drag.
    if !single
        && ui.input(|i| i.pointer.primary_down())
        && ui
            .input(|i| i.pointer.press_origin())
            .is_some_and(|p| geometry.dividers.iter().any(|d| d.handle().contains(p)))
        && app.shell.center.picker.is_none()
        && app.ui.modal.is_none()
        && !app.ui.palette_open
    {
        app.shell.center.resizing = true;
    }
    for (id, rect) in &rects {
        if let Some(tab) = set.pane_tab(*id).and_then(|t| set.tabs.iter().find(|t2| t2.id == t)).cloned() {
            pane(app, ui, ws, *rect, tab, *id);
            if attention.rings.contains(id) {
                ui.painter().rect_stroke(
                    *rect,
                    CornerRadius::ZERO,
                    Stroke::new(2.0, c::YELLOW),
                    egui::StrokeKind::Inside,
                );
            }
        }
    }
    if !single {
        for divider in &geometry.dividers {
            ui.painter().rect_filled(divider.rect, CornerRadius::ZERO, c::LINE);
            let id = ui.scope_id().with(("pane-divider", ws, &divider.path, divider.index));
            let response = ui.interact(divider.handle(), id, egui::Sense::click_and_drag());
            response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::Role::Button, true, "칸 크기 조절 · 두 번 누르면 크기를 똑같이 맞춰요")
            });
            if response.hovered() || response.dragged() {
                ui.ctx().set_cursor_icon(match divider.axis {
                    Axis::Horizontal => egui::CursorIcon::ResizeHorizontal,
                    Axis::Vertical => egui::CursorIcon::ResizeVertical,
                });
                ui.painter().rect_filled(divider.rect, CornerRadius::ZERO, c::EMBER);
            }
            if response.double_clicked() {
                app.ui.tabset_mut(&ws).equalize_split(&divider.path);
            } else if response.dragged() {
                app.shell.center.resizing = true;
                let delta = match divider.axis {
                    Axis::Horizontal => response.drag_delta().x,
                    Axis::Vertical => response.drag_delta().y,
                };
                app.ui.tabset_mut(&ws).resize_divider(divider, delta, min);
                ui.ctx().request_repaint();
            }
        }
    }
    drag::show(app, ui, ws, body, &rects);
}
