//! Window shell: title bar, sidebar (or icon rail), tabs, center, session bar, right panel,
//! and overlays (palette, modals, toasts). Layout follows docs/design (Graphite Wick).

pub mod actions;
mod center;
pub mod data;
pub mod gather;
pub mod import;
pub(crate) mod keys;
pub mod layout;
pub mod modal;
pub mod new_project;
mod palette;
pub mod panes;
mod right;
mod session_bar;
mod settings_page;
mod sidebar;
mod split_picker;
mod start;
mod tabs;
mod titlebar;
pub(crate) mod toasts;
pub mod widgets;

pub use modal::{dialog, dialog_title, show_new_session_modal, show_rename_modal};
pub use start::show_start_tab;

use crate::App;
use crate::client::HostKey;
use crate::state::Page;
use crate::theme::{c, size};
use egui::{Rect, Sense, Stroke};

pub struct State {
    pub layout: layout::State,
    pub keys: keys::State,
    pub palette: palette::State,
    pub modal: modal::State,
    pub new_project: new_project::State,
    pub sidebar: sidebar::State,
    pub center: center::State,
    pub gather: gather::State,
    pub import: import::State,
    pub right: right::State,
    drop_hover: bool,
    /// This computer's host answered at least once (a later loss is "연결 끊김").
    pub ever_connected: bool,
    /// Verification aid: `RUNWICK_UI_OVERLAY=palette|new-session|new-project|rename|flyout|workers|stop` (and the
    /// collaboration ones in `views::collab::verify_overlay`) opens that overlay once the data it
    /// needs is loaded (overlays are not part of `RUNWICK_UI_STATE`).
    overlay_request: Option<String>,
}

impl Default for State {
    fn default() -> Self {
        // A verification run that passes its own UI state must not be overridden by the saved one.
        let skip_restore = hook_env!("RUNWICK_UI_STATE").is_some();
        Self {
            layout: layout::State::new(skip_restore),
            keys: keys::State::default(),
            palette: palette::State::default(),
            modal: modal::State::default(),
            new_project: new_project::State::default(),
            sidebar: sidebar::State::default(),
            center: center::State::default(),
            gather: gather::State::default(),
            import: import::State::default(),
            right: right::State::default(),
            drop_hover: false,
            ever_connected: false,
            overlay_request: hook_env!("RUNWICK_UI_OVERLAY"),
        }
    }
}

pub fn on_connected(app: &mut App, host: HostKey) {
    if host == HostKey::Local {
        import::on_connected(app);
        app.shell.ever_connected = true;
        layout::on_connected(app);
    }
}

pub fn on_exit(app: &mut App) {
    crate::views::notes::on_exit(app);
    crate::views::history::commit_title(app);
    layout::flush(app);
    crate::views::docs::save_drafts(app);
    crate::presence::on_window_closed(app);
}

/// Welcome when there is no project at all; settings when asked; otherwise the workroom.
fn effective_page(app: &mut App) -> Page {
    if app.ui.page == Page::Settings {
        return Page::Settings;
    }
    let page = match data::projects(app).data {
        Some(list) if data::visible_projects(&list).next().is_none() => Page::Welcome,
        Some(_) => Page::Work,
        // Unknown yet: keep what we had (the workroom shows its own loading states).
        None => app.ui.page,
    };
    app.ui.page = page;
    page
}

fn behind_settings(app: &mut App) -> Page {
    match data::projects(app).data {
        Some(list) if data::visible_projects(&list).next().is_none() => Page::Welcome,
        _ => Page::Work,
    }
}

pub fn show(app: &mut App, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
    let ctx = ui.ctx().clone();
    frame.set_traffic_lights_position(&ctx, egui::Rangef::new(0.0, size::TITLEBAR), 14.0);
    right::track_focus(app, &ctx);
    keys::track_ime(app, &ctx);
    app.feat.history.title_drawn = false;
    keys::handle(app, &ctx);
    crate::views::lifecycle::tick(app, &ctx, app.shell.keys.composing);
    dropped(app, &ctx);
    layout::validate(app);
    gather::follow(app);
    crate::presence::apply_open_request(app);
    crate::views::assistant::frame(app, &ctx);
    open_requested_overlay(app, &ctx);
    let page = effective_page(app);
    // Settings is a dialog: what it was opened from stays behind it.
    let settings = page == Page::Settings;
    let page = if settings { behind_settings(app) } else { page };
    app.ui.sync_panel();
    let room = app.ui.worker_fits(ctx.content_rect().width() - sidebar_width(app, &ctx));
    crate::views::collab::drawer::watch(app, room);
    crate::views::collab::split_ask::tell(app);
    titlebar::show(app, ui, page);
    // A window the host refused shows why and what to do, instead of failing lists.
    if crate::views::window_refusal::show(app, ui) {
        if matches!(app.ui.modal, Some(crate::state::Modal::Quit))
            && !crate::views::lifecycle::show_quit_modal(app, &ctx)
        {
            app.ui.modal = None;
        }
        toasts::show(app, &ctx);
        return;
    }
    match page {
        Page::Welcome => start::show_welcome(app, ui),
        Page::Settings | Page::Work => work(app, ui),
    }
    if settings {
        settings_page::show(app, &ctx);
    }
    crate::views::collab::show_overlays(app, &ctx);
    import::show_cards(app, &ctx);
    modal::show_container(app, &ctx);
    crate::views::refresh::show_overlay(app, &ctx);
    palette::show(app, &ctx);
    split_picker::show(app, &ctx);
    keys::handle_unhandled_escape(app, &ctx);
    crate::views::history::finish_title_frame(app);
    toasts::show(app, &ctx);
    drop_overlay(app, &ctx);
    crate::views::notes::tick(app, &ctx);
    crate::views::notes::show_overlays(app, &ctx);
    layout::tick(app, &ctx);
}

struct WorkGeometry {
    narrow: bool,
    rail: bool,
    overlay: bool,
    center: Rect,
}

fn sidebar_width(app: &App, ctx: &egui::Context) -> f32 {
    let narrow = ctx.content_rect().width() <= size::NARROW_WINDOW + 0.5;
    if narrow || app.ui.sidebar_collapsed { size::SIDEBAR_COLLAPSED } else { app.ui.sidebar_width }
}

/// The right panel that opens next leaves the keyboard where it is.
pub fn open_panel_quietly(app: &mut App) {
    right::open_quietly(app);
}

fn work_geometry(app: &App, ctx: &egui::Context) -> WorkGeometry {
    let window = ctx.content_rect();
    let narrow = window.width() <= size::NARROW_WINDOW + 0.5;
    let rail = narrow || app.ui.sidebar_collapsed;
    let sidebar = sidebar_width(app, ctx);
    let right = app.ui.panel_width();
    let overlay = app.ui.right.is_some() && window.width() - sidebar - right < size::CENTER_MIN;
    let mut center = window;
    center.min.x += sidebar;
    center.min.y += size::TITLEBAR;
    if app.ui.right.is_some() && !overlay {
        center.max.x -= right;
    }
    WorkGeometry { narrow, rail, overlay, center }
}

fn work(app: &mut App, ui: &mut egui::Ui) {
    let ctx = ui.ctx().clone();
    let geometry = work_geometry(app, &ctx);
    let (narrow, rail, overlay) = (geometry.narrow, geometry.rail, geometry.overlay);
    if !narrow {
        app.shell.sidebar.flyout = false;
    }
    if rail {
        sidebar::rail::show(app, ui, narrow);
    } else {
        sidebar::show(app, ui);
    }
    let panel = app.ui.right;
    if let (Some(p), false) = (&panel, overlay) {
        right::show_docked(app, ui, p);
    }
    center::show(app, ui);
    if let (Some(p), true) = (&panel, overlay) {
        right::show_overlay(app, &ctx, p);
    }
    if panel.is_none() {
        app.shell.right.rect = None;
    }
    if rail && narrow {
        sidebar::rail::flyout(app, &ctx);
    }
}

fn open_requested_overlay(app: &mut App, ctx: &egui::Context) {
    let Some(req) = app.shell.overlay_request.clone() else { return };
    // Needs no project: it is also how the first one is made.
    if req == "new-project" {
        new_project::open(app, None);
        app.shell.overlay_request = None;
        return;
    }
    let (Some(ws), Some(project)) = (app.ui.selected_ws, app.ui.selected_project) else { return };
    if data::workspaces(app).data.is_none() || data::projects(app).data.is_none() {
        return;
    }
    match req.as_str() {
        "palette" => palette::open(app, ctx),
        "split-picker" => panes::perform(app, panes::Command::Split(crate::state::layout::Direction::Right)),
        "flyout" => app.shell.sidebar.flyout = true,
        "stop" => match app.ui.focused_tab().map(|t| t.kind.clone()) {
            Some(crate::state::TabKind::Terminal { host, session }) => app.shell.modal.ask_stop(host, session),
            _ => return,
        },
        "workers" => {
            let Some(list) = data::sessions_in(app, ws).data else { return };
            app.shell.sidebar.expanded_parents.extend(list.iter().filter_map(|s| s.session.parent_id));
        }
        "new-session" => app.ui.modal = Some(crate::state::Modal::NewSession { ws }),
        "rename" => {
            let target = crate::state::RenameTarget::Project { host: HostKey::Local, id: project };
            app.ui.modal = Some(crate::state::Modal::Rename { target });
        }
        other if crate::views::collab::verify_overlay(app, other) => {}
        other => tracing::warn!("unknown overlay request: {other}"),
    }
    app.shell.overlay_request = None;
}

/// Invisible drag handle along a panel edge. Returns the horizontal drag delta.
pub(crate) fn resize_handle(ui: &mut egui::Ui, rect: Rect, id: &str) -> Option<f32> {
    let resp = ui.interact(rect, ui.scope_id().with(id), Sense::drag());
    if resp.hovered() || resp.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        let x = rect.center().x;
        ui.painter().vline(
            x,
            rect.y_range(),
            Stroke::new(2.0, if resp.dragged() { c::text_3() } else { c::line_strong() }),
        );
    }
    resp.dragged().then(|| resp.drag_delta().x).filter(|d| *d != 0.0)
}

/// Folders dropped on the window open as projects, files go to a chat.
fn dropped(app: &mut App, ctx: &egui::Context) {
    let (hover, dropped) = ctx.input(|i| {
        let hover = i.raw.hovered_files.iter().any(|f| f.path.as_ref().is_some_and(|p| p.is_dir()));
        let dropped: Vec<std::path::PathBuf> = i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect();
        (hover, dropped)
    });
    app.shell.drop_hover = hover;
    let (folders, files): (Vec<_>, Vec<_>) = dropped.into_iter().partition(|path| path.is_dir());
    for path in folders {
        actions::open_folder(app, path.to_string_lossy().to_string(), None);
    }
    if !files.is_empty() && !crate::views::assistant::chat::images::drop_files(app, ctx, files) {
        app.toast_info("폴더만 열 수 있어요. 파일이 있는 폴더를 끌어다 놓으세요");
    }
}

fn drop_overlay(app: &mut App, ctx: &egui::Context) {
    if !app.shell.drop_hover {
        return;
    }
    let screen = ctx.content_rect();
    let layer = egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("drop-overlay"));
    // Known as a layer over the window like an area is (what it covers is not on screen, e.g. for
    // the assistant's cards), while the pointer still goes through it.
    let state = egui::AreaState {
        pivot_pos: Some(screen.min),
        size: Some(screen.size()),
        interactable: false,
        ..Default::default()
    };
    ctx.memory_mut(|m| m.areas_mut().set_state(layer, state));
    let painter = ctx.layer_painter(layer);
    painter.rect_filled(screen, egui::CornerRadius::ZERO, c::shade(140));
    let r = screen.shrink(24.0);
    painter.rect_stroke(r, egui::CornerRadius::same(14), Stroke::new(1.5, c::ember()), egui::StrokeKind::Inside);
    painter.text(
        r.center(),
        egui::Align2::CENTER_CENTER,
        "놓으면 폴더를 프로젝트로 열어요",
        crate::theme::medium(16.0),
        c::text_strong(),
    );
}
