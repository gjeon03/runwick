//! Shared pane commands and deferred content placement. Picking never creates an empty pane.

mod attention;
mod drag;
mod draw;

use super::split_picker;
use crate::state::layout::{Direction, PaneId, Preset, PresetResult};
use crate::state::{Page, TabId, TabKind, WsKey};
use crate::{App, icons};
pub(super) use draw::show;
use egui::{Rect, Vec2};

pub const HEADER: f32 = 30.0;
pub const TOO_SMALL: &str = "칸이 너무 작아져서 더 나눌 수 없어요";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Split(Direction),
    Focus(Direction),
    Cycle(bool),
    Zoom,
    Equalize,
    Preset(Preset),
    Resize(Direction),
    Replace,
    Close,
    CloseAll,
}

/// Icon that pictures where a new pane goes (a dashed panel on that side).
pub fn split_icon(direction: Direction) -> &'static str {
    match direction {
        Direction::Left => icons::PANEL_LEFT_DASHED,
        Direction::Right => icons::PANEL_RIGHT_DASHED,
        Direction::Up => icons::PANEL_TOP_DASHED,
        Direction::Down => icons::PANEL_BOTTOM_DASHED,
    }
}

/// Icon that pictures the arrangement a preset produces.
pub fn preset_icon(preset: Preset) -> &'static str {
    match preset {
        Preset::Columns2 => icons::COLUMNS_2,
        Preset::Rows2 => icons::ROWS_2,
        Preset::Columns3 => icons::COLUMNS_3,
        Preset::Grid => icons::GRID_2X2,
    }
}

/// Icon for a pane command in menus and the palette.
pub fn command_icon(command: Command) -> &'static str {
    match command {
        Command::Split(direction) => split_icon(direction),
        Command::Preset(preset) => preset_icon(preset),
        Command::Focus(Direction::Left) => icons::ARROW_LEFT,
        Command::Focus(Direction::Right) => icons::ARROW_RIGHT,
        Command::Focus(Direction::Up) => icons::ARROW_UP,
        Command::Focus(Direction::Down) => icons::ARROW_DOWN,
        Command::Cycle(true) => icons::CHEVRON_LEFT,
        Command::Cycle(false) => icons::CHEVRON_RIGHT,
        Command::Zoom => icons::MAXIMIZE_2,
        Command::Equalize => icons::EQUAL,
        Command::Resize(Direction::Left | Direction::Right) => icons::MOVE_HORIZONTAL,
        Command::Resize(Direction::Up | Direction::Down) => icons::MOVE_VERTICAL,
        Command::Replace => icons::REPLACE,
        Command::Close => icons::X,
        Command::CloseAll => icons::SQUARE_X,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Target {
    Split { pane: PaneId, direction: Direction },
    Replace(PaneId),
}

impl Target {
    pub fn pane(self) -> PaneId {
        match self {
            Self::Split { pane, .. } | Self::Replace(pane) => pane,
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Split { direction: Direction::Right, .. } => "오른쪽에 열어요",
            Self::Split { direction: Direction::Left, .. } => "왼쪽에 열어요",
            Self::Split { direction: Direction::Down, .. } => "아래에 열어요",
            Self::Split { direction: Direction::Up, .. } => "위에 열어요",
            Self::Replace(_) => "이 칸에 열어요",
        }
    }
}

pub fn perform(app: &mut App, command: Command) {
    if app.ui.page != Page::Work {
        return;
    }
    let Some(ws) = app.ui.shown() else { return };
    let Some(pane) = app.ui.tabset(&ws).and_then(|s| s.focused_pane) else { return };
    let (body, min) = dimensions(app);
    match command {
        Command::Split(direction) => {
            let target = Target::Split { pane, direction };
            if target_rect(app, ws, target).is_some() {
                split_picker::open(app, ws, target);
            } else {
                app.toast_info(TOO_SMALL);
            }
        }
        Command::Replace => split_picker::open(app, ws, Target::Replace(pane)),
        Command::Focus(direction) => app.ui.tabset_mut(&ws).focus_neighbor(direction, body, min),
        Command::Cycle(reverse) => app.ui.tabset_mut(&ws).focus_next(reverse),
        Command::Zoom => {
            let set = app.ui.tabset_mut(&ws);
            set.zoomed = set.pane_count() > 1 && !set.zoomed;
        }
        Command::Equalize => app.ui.tabset_mut(&ws).equalize(),
        Command::Preset(preset) => match app.ui.tabset_mut(&ws).apply_preset(preset, body, min) {
            PresetResult::Applied { panes, reduced: true } => {
                app.toast_info(&format!("열린 탭이 {panes}개라 {panes}칸으로 배치했어요"));
            }
            PresetResult::Applied { .. } => {}
            PresetResult::TooFewTabs => app.toast_info("열린 탭이 1개라 배치를 바꾸지 않았어요"),
            PresetResult::TooSmall => app.toast_info("창이 좁아서 이 배치를 쓸 수 없어요"),
        },
        Command::Resize(direction) => app.ui.tabset_mut(&ws).move_divider(direction, body, min, 40.0),
        Command::Close => app.ui.tabset_mut(&ws).close_pane(pane),
        Command::CloseAll => app.ui.tabset_mut(&ws).close_all_panes(),
    }
}

pub(super) fn dimensions(app: &App) -> (Rect, Vec2) {
    (app.shell.center.body, app.shell.center.minimum)
}

pub(crate) fn target_rect(app: &App, ws: WsKey, target: Target) -> Option<Rect> {
    let set = app.ui.tabset(&ws)?;
    let (body, min) = dimensions(app);
    match target {
        Target::Split { pane, direction } => set.preview_split(pane, direction, body, min),
        Target::Replace(pane) => {
            if set.zoomed || !set.fits(body, min) {
                set.pane_tab(pane).map(|_| {
                    let mut rect = body;
                    rect.min.y += app.shell.center.pane_band_height;
                    rect
                })
            } else {
                set.geometry(body, min).panes.into_iter().find(|(id, _)| *id == pane).map(|(_, rect)| rect)
            }
        }
    }
}

pub(crate) fn target_grid(app: &App, ws: WsKey, target: Target) -> Option<(u16, u16)> {
    let rect = target_rect(app, ws, target)?;
    let split = matches!(target, Target::Split { .. }) || app.ui.tabset(&ws)?.pane_count() > 1;
    let area = rect.size() - Vec2::new(0.0, crate::theme::size::SESSION_BAR + if split { HEADER } else { 0.0 });
    Some(app.shell.center.grid_for(area))
}

pub fn open_tab(app: &mut App, ws: WsKey, id: TabId, direction: Direction) {
    let Some(pane) = app.ui.tabset(&ws).and_then(|s| s.focused_pane) else { return };
    place_tab(app, ws, id, Target::Split { pane, direction });
}

pub fn open_kind(app: &mut App, ws: WsKey, kind: TabKind, direction: Direction) {
    let ws = app.ui.place_for(ws);
    let Some(pane) = app.ui.tabset(&ws).and_then(|s| s.focused_pane) else {
        app.ui.open_tab(ws, kind);
        return;
    };
    place_kind(app, ws, kind, Target::Split { pane, direction });
}

pub(crate) fn place_kind(app: &mut App, ws: WsKey, kind: TabKind, target: Target) -> bool {
    if let Some(id) = app.ui.tabset(&ws).and_then(|set| set.tabs.iter().find(|tab| tab.kind == kind)).map(|tab| tab.id)
    {
        return place_tab(app, ws, id, target);
    }
    if target_rect(app, ws, target).is_none() {
        app.toast_info(TOO_SMALL);
        return false;
    }
    let id = app.ui.ensure_tab(ws, kind);
    place_tab(app, ws, id, target)
}

pub(crate) fn place_tab(app: &mut App, ws: WsKey, id: TabId, target: Target) -> bool {
    let (body, min) = dimensions(app);
    let set = app.ui.tabset_mut(&ws);
    match target {
        Target::Replace(pane) if set.pane_tab(pane).is_some() => {
            set.show_in_pane(id, pane);
            true
        }
        Target::Split { pane, direction } => {
            if set.pane_tab(pane) == Some(id) {
                app.toast_info("이미 이 칸에 열려 있어요");
                return false;
            }
            if set.split_tab(id, pane, direction, body, min).is_some() {
                set.zoomed = false;
                true
            } else {
                app.toast_info(TOO_SMALL);
                false
            }
        }
        _ => {
            app.toast_info("열려 있던 칸이 닫혔어요. 다시 골라 주세요");
            false
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod interaction_tests;
