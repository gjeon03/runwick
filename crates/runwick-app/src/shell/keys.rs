//! Global shortcuts. Only Command shortcuts are taken while a terminal or text field has focus;
//! nothing is intercepted while an input method is composing (Korean, Japanese, ...).

use super::{actions, panes};
use crate::App;
use crate::state::RightPanel;
use crate::state::layout::Direction;
use egui::{Event, ImeEvent, Key, Modifiers};

#[derive(Default)]
pub struct State {
    /// An IME composition is in progress.
    pub composing: bool,
    /// A dialog/editor that owned Escape at frame start may close while it handles the key.
    escape_owned: bool,
    /// egui surrenders ordinary editor focus before widgets run on an Escape frame.
    text_edit_focused: bool,
}

impl State {
    fn begin_frame(&mut self, ctx: &egui::Context, overlay: bool) {
        self.escape_owned = self.text_edit_focused || ctx.text_edit_focused() || overlay;
    }

    fn unhandled_escape(&mut self, ctx: &egui::Context, overlay: bool) -> bool {
        self.text_edit_focused = ctx.text_edit_focused();
        !self.composing
            && !self.escape_owned
            && !overlay
            && !self.text_edit_focused
            && ctx.input(|i| i.key_pressed(Key::Escape) && i.modifiers.is_none())
    }
}

pub fn track_ime(app: &mut App, ctx: &egui::Context) {
    ctx.input(|i| {
        for e in &i.events {
            if let Event::Ime(ime) = e {
                match ime {
                    ImeEvent::Preedit { text, .. } => app.shell.keys.composing = !text.is_empty(),
                    ImeEvent::Commit(_) => app.shell.keys.composing = false,
                    _ => {}
                }
            }
        }
    });
}

pub(crate) fn take(ctx: &egui::Context, mods: Modifiers, key: Key) -> bool {
    let mods = platform_modifiers(mods, ctx.os().is_mac());
    ctx.input_mut(|i| {
        let mut taken = false;
        i.events.retain(|event| {
            let matched = matches!(event, Event::Key { key: pressed, modifiers, pressed: true, .. }
                if *pressed == key && *modifiers == mods);
            taken |= matched;
            !matched
        });
        taken
    })
}

fn platform_modifiers(mut mods: Modifiers, mac: bool) -> Modifiers {
    if mods.command {
        if mac {
            mods.mac_cmd = true;
        } else {
            mods.ctrl = true;
        }
    }
    mods
}

fn pane_shortcuts() -> [(Modifiers, Key, panes::Command); 14] {
    use panes::Command;
    let cmd = Modifiers::COMMAND;
    [
        (cmd, Key::D, Command::Split(Direction::Right)),
        (cmd | Modifiers::SHIFT, Key::D, Command::Split(Direction::Down)),
        (cmd | Modifiers::ALT, Key::ArrowLeft, Command::Focus(Direction::Left)),
        (cmd | Modifiers::ALT, Key::ArrowRight, Command::Focus(Direction::Right)),
        (cmd | Modifiers::ALT, Key::ArrowUp, Command::Focus(Direction::Up)),
        (cmd | Modifiers::ALT, Key::ArrowDown, Command::Focus(Direction::Down)),
        (cmd, Key::OpenBracket, Command::Cycle(true)),
        (cmd, Key::CloseBracket, Command::Cycle(false)),
        (cmd | Modifiers::SHIFT, Key::Enter, Command::Zoom),
        (cmd | Modifiers::CTRL, Key::Equals, Command::Equalize),
        (cmd | Modifiers::CTRL, Key::ArrowLeft, Command::Resize(Direction::Left)),
        (cmd | Modifiers::CTRL, Key::ArrowRight, Command::Resize(Direction::Right)),
        (cmd | Modifiers::CTRL, Key::ArrowUp, Command::Resize(Direction::Up)),
        (cmd | Modifiers::CTRL, Key::ArrowDown, Command::Resize(Direction::Down)),
    ]
}

fn take_pane_command(ctx: &egui::Context) -> Option<panes::Command> {
    pane_shortcuts().into_iter().find_map(|(mods, key, command)| take(ctx, mods, key).then_some(command))
}

const DIGITS: [Key; 9] =
    [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6, Key::Num7, Key::Num8, Key::Num9];

/// Handle global shortcuts before any widget sees the keys.
pub fn handle(app: &mut App, ctx: &egui::Context) {
    super::center::prepare_panes(app, ctx);
    let overlay = overlay_owns_escape(app);
    app.shell.keys.begin_frame(ctx, overlay);
    if app.shell.keys.composing
        || app.ui.modal.is_some()
        || app.shell.modal.confirmation_open()
        || app.shell.center.picker.is_some()
    {
        return;
    }
    let cmd = Modifiers::COMMAND;
    if !overlay && take(ctx, cmd | Modifiers::SHIFT, Key::M) {
        actions::toggle_right(app, RightPanel::Memo);
    }
    // Taken before any widget runs, so a focused terminal (the assistant's own too) never gets it.
    if !overlay && take(ctx, cmd, Key::J) {
        crate::views::assistant::toggle(app);
    }
    // ⌘K toggles the palette from anywhere except over a modal dialog.
    if take(ctx, cmd, Key::K) {
        if app.ui.palette_open {
            super::palette::close(app, ctx);
        } else {
            super::palette::open(app, ctx);
        }
        return;
    }
    if app.ui.palette_open {
        return;
    }
    if let Some(command) = take_pane_command(ctx) {
        panes::perform(app, command);
    } else if take(ctx, cmd | Modifiers::SHIFT, Key::F) {
        app.ui.page = crate::state::Page::Work;
        app.ui.show_panel_root(RightPanel::History, None);
    } else if take(ctx, cmd, Key::T) {
        actions::new_session(app);
    } else if take(ctx, cmd, Key::O) {
        actions::open_folder_dialog(app, None);
    } else if take(ctx, cmd, Key::Comma) {
        actions::open_settings(app, None);
    } else if take(ctx, cmd, Key::W) {
        close_active_tab(app);
    } else if let Some(n) = DIGITS.iter().position(|k| take(ctx, cmd, *k)) {
        focus_tab(app, n);
    }
}

fn overlay_owns_escape(app: &App) -> bool {
    app.ui.palette_open
        || app.ui.modal.is_some()
        || app.shell.modal.confirmation_open()
        || app.shell.center.picker.is_some()
}

/// Widgets see Escape first. A terminal consumes it after encoding it for the CLI.
pub fn handle_unhandled_escape(app: &mut App, ctx: &egui::Context) {
    let overlay = overlay_owns_escape(app);
    if app.shell.keys.unhandled_escape(ctx, overlay) {
        escape(app, ctx);
    }
}

fn close_active_tab(app: &mut App) {
    if app.ui.page != crate::state::Page::Work {
        return;
    }
    let Some(ws) = app.ui.shown() else { return };
    let Some(set) = app.ui.tabset(&ws) else { return };
    let target = set.focused_tab();
    if let Some(id) = target {
        actions::close_tab(app, ws, id);
    }
}

fn focus_tab(app: &mut App, n: usize) {
    let Some(ws) = app.ui.shown() else { return };
    let set = app.ui.tabset_mut(&ws);
    set.select_number(n);
    app.ui.page = crate::state::Page::Work;
}

/// Esc closes the topmost app overlay. In a terminal it belongs to the CLI.
fn escape(app: &mut App, ctx: &egui::Context) {
    if app.shell.sidebar.flyout {
        app.shell.sidebar.flyout = false;
        consume_esc(ctx);
        return;
    }
    if app.ui.page == crate::state::Page::Settings {
        if !ctx.text_edit_focused() {
            app.ui.page = crate::state::Page::Work;
            consume_esc(ctx);
        }
        return;
    }
    if app.ui.right.is_some() {
        super::right::close(app, ctx);
        consume_esc(ctx);
    }
}

fn consume_esc(ctx: &egui::Context) {
    ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key_event(key: Key, modifiers: Modifiers) -> Event {
        Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }
    }

    #[test]
    fn settings_lie_over_the_workroom_and_escape_closes_them() {
        let ctx = egui::Context::default();
        let mut app = App::offline(&ctx);
        assert!(!app.ui.covered());
        actions::open_settings(&mut app, None);
        assert!(app.ui.covered(), "typing does not reach the terminal behind");
        let events = vec![key_event(Key::Escape, Modifiers::NONE)];
        ctx.run_ui(egui::RawInput { events, ..Default::default() }, |_| {
            handle(&mut app, &ctx);
            handle_unhandled_escape(&mut app, &ctx);
        })
        .textures_delta
        .clear();
        assert!(!app.ui.covered());
    }

    #[test]
    fn a_shell_close_dialog_keeps_command_w_off_the_active_agent_tab() {
        use crate::client::HostKey;
        use crate::state::{Page, TabKind, WsKey};
        use uuid::Uuid;

        let ctx = egui::Context::default();
        ctx.set_os(egui::os::OperatingSystem::Mac);
        let mut app = App::offline(&ctx);
        let ws = WsKey { host: HostKey::Local, id: Uuid::new_v4() };
        app.ui.page = Page::Work;
        app.ui.selected_ws = Some(ws);
        let shell = app.ui.open_tab(ws, TabKind::Terminal { host: ws.host, session: Uuid::new_v4() });
        let agent = app.ui.open_tab(ws, TabKind::Terminal { host: ws.host, session: Uuid::new_v4() });
        actions::close_tab_as(&mut app, ws, shell, Some(actions::CloseRun::Ask));
        let command = Modifiers::MAC_CMD | Modifiers::COMMAND;
        for events in [vec![], vec![key_event(Key::W, command)], vec![key_event(Key::K, command)]] {
            ctx.run_ui(egui::RawInput { events, ..Default::default() }, |_| handle(&mut app, &ctx))
                .textures_delta
                .clear();
            let set = app.ui.tabset(&ws).unwrap();
            assert_eq!(set.tabs.iter().map(|t| t.id).collect::<Vec<_>>(), [shell, agent]);
            assert_eq!(set.focused_tab(), Some(agent));
            assert!(app.shell.modal.close_shell.is_some() && !app.ui.palette_open);
        }
    }

    #[test]
    fn pane_shortcuts_dispatch_and_consume_before_a_focused_editor() {
        use panes::Command;
        let cmd = Modifiers::MAC_CMD | Modifiers::COMMAND;
        let cases = [
            (cmd, Key::D, Command::Split(Direction::Right)),
            (cmd | Modifiers::SHIFT, Key::D, Command::Split(Direction::Down)),
            (cmd | Modifiers::ALT, Key::ArrowLeft, Command::Focus(Direction::Left)),
            (cmd | Modifiers::ALT, Key::ArrowRight, Command::Focus(Direction::Right)),
            (cmd | Modifiers::ALT, Key::ArrowUp, Command::Focus(Direction::Up)),
            (cmd | Modifiers::ALT, Key::ArrowDown, Command::Focus(Direction::Down)),
            (cmd, Key::OpenBracket, Command::Cycle(true)),
            (cmd, Key::CloseBracket, Command::Cycle(false)),
            (cmd | Modifiers::SHIFT, Key::Enter, Command::Zoom),
            (cmd | Modifiers::CTRL, Key::Equals, Command::Equalize),
            (cmd | Modifiers::CTRL, Key::ArrowLeft, Command::Resize(Direction::Left)),
            (cmd | Modifiers::CTRL, Key::ArrowRight, Command::Resize(Direction::Right)),
            (cmd | Modifiers::CTRL, Key::ArrowUp, Command::Resize(Direction::Up)),
            (cmd | Modifiers::CTRL, Key::ArrowDown, Command::Resize(Direction::Down)),
        ];
        for (modifiers, key, expected) in cases {
            let ctx = egui::Context::default();
            ctx.set_os(egui::os::OperatingSystem::Mac);
            let id = egui::Id::unique("shortcut-editor");
            let original = "first line\nsecond line\nthird line";
            let mut text = original.to_owned();
            let cursor = egui::text::CCursorRange::one(egui::text::CCursor::new(14));
            let mut output = ctx.run_ui(Default::default(), |ui| {
                let mut editor = egui::TextEdit::multiline(&mut text).id(id).show(ui);
                editor.response.request_focus();
                editor.state.cursor.set_char_range(Some(cursor));
                editor.state.store(&ctx, id);
            });
            output.textures_delta.clear();
            let input = egui::RawInput { events: vec![key_event(key, modifiers)], ..Default::default() };
            let mut output = ctx.run_ui(input, |ui| {
                assert!(ctx.text_edit_focused());
                assert_eq!(take_pane_command(&ctx), Some(expected));
                assert!(ctx.input(|i| i.events.is_empty()), "{expected:?} leaked to the editor or terminal");
                assert_eq!(take_pane_command(&ctx), None);
                let editor = egui::TextEdit::multiline(&mut text).id(id).show(ui);
                assert_eq!(editor.cursor_range, Some(cursor), "{expected:?} moved the editor cursor");
            });
            output.textures_delta.clear();
            assert_eq!(text, original, "{expected:?} edited the document");
        }
    }

    #[test]
    fn shortcuts_do_not_capture_modifier_prefixes_or_plain_editor_keys() {
        let cmd = Modifiers::MAC_CMD | Modifiers::COMMAND;
        let cases = [
            (Modifiers::NONE, Key::D),
            (Modifiers::CTRL, Key::D),
            (cmd | Modifiers::ALT, Key::D),
            (cmd | Modifiers::CTRL, Key::D),
            (cmd | Modifiers::SHIFT | Modifiers::ALT, Key::D),
            (cmd | Modifiers::SHIFT, Key::OpenBracket),
            (cmd | Modifiers::SHIFT | Modifiers::ALT, Key::ArrowLeft),
            (cmd | Modifiers::ALT | Modifiers::CTRL, Key::ArrowRight),
            (cmd | Modifiers::SHIFT | Modifiers::CTRL, Key::ArrowUp),
            (cmd | Modifiers::ALT | Modifiers::SHIFT, Key::Enter),
            (cmd, Key::Equals),
            (cmd | Modifiers::SHIFT | Modifiers::CTRL, Key::Equals),
        ];
        for (modifiers, key) in cases {
            let ctx = egui::Context::default();
            ctx.set_os(egui::os::OperatingSystem::Mac);
            let input = egui::RawInput { events: vec![key_event(key, modifiers)], ..Default::default() };
            let mut output = ctx.run_ui(input, |_| {
                assert_eq!(take_pane_command(&ctx), None, "{modifiers:?} {key:?}");
                assert!(ctx.input(|i| i.key_pressed(key)));
            });
            output.textures_delta.clear();
        }
        let ctx = egui::Context::default();
        ctx.set_os(egui::os::OperatingSystem::Mac);
        let input = egui::RawInput { events: vec![key_event(Key::K, cmd | Modifiers::CTRL)], ..Default::default() };
        let mut output = ctx.run_ui(input, |_| {
            assert!(!take(&ctx, Modifiers::COMMAND, Key::K));
            assert!(ctx.input(|i| i.key_pressed(Key::K)));
        });
        output.textures_delta.clear();
    }

    #[test]
    fn command_shortcuts_use_control_on_non_mac_platforms() {
        let ctx = egui::Context::default();
        ctx.set_os(egui::os::OperatingSystem::Windows);
        let modifiers = Modifiers::COMMAND | Modifiers::CTRL;
        let input = egui::RawInput { events: vec![key_event(Key::D, modifiers)], ..Default::default() };
        let mut output = ctx.run_ui(input, |_| {
            assert_eq!(take_pane_command(&ctx), Some(panes::Command::Split(Direction::Right)));
            assert!(ctx.input(|i| i.events.is_empty()));
        });
        output.textures_delta.clear();
    }

    #[test]
    fn cmd_j_toggles_the_assistant() {
        let ctx = egui::Context::default();
        ctx.set_os(egui::os::OperatingSystem::Mac);
        let mut app = crate::App::offline(&ctx);
        app.ui.right = Some(RightPanel::History);
        let id = egui::Id::unique("focused-editor");
        let mut text = String::from("draft");
        let mut output = ctx.run_ui(Default::default(), |ui| {
            egui::TextEdit::singleline(&mut text).id(id).show(ui).response.request_focus();
        });
        output.textures_delta.clear();
        let cmd = Modifiers::MAC_CMD | Modifiers::COMMAND;
        for expected in [Some(RightPanel::Assistant), None, Some(RightPanel::Assistant)] {
            let input = egui::RawInput { events: vec![key_event(Key::J, cmd)], ..Default::default() };
            let mut output = ctx.run_ui(input, |ui| {
                handle(&mut app, &ctx);
                assert!(ctx.input(|i| i.events.is_empty()), "⌘J leaked to the focused editor or terminal");
                egui::TextEdit::singleline(&mut text).id(id).show(ui);
            });
            output.textures_delta.clear();
            assert_eq!(app.ui.right, expected);
        }
        assert_eq!(text, "draft");
        app.ui.palette_open = true;
        let input = egui::RawInput { events: vec![key_event(Key::J, cmd)], ..Default::default() };
        let mut output = ctx.run_ui(input, |_| handle(&mut app, &ctx));
        output.textures_delta.clear();
        assert_eq!(app.ui.right, Some(RightPanel::Assistant), "an open overlay keeps the key, as with ⌘⇧M");
    }

    fn escape_key() -> Event {
        Event::Key { key: Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }
    }

    #[test]
    fn editor_handles_escape_before_panel_and_next_unhandled_escape_can_close_it() {
        let ctx = egui::Context::default();
        let mut keys = State::default();
        let mut text = "Draft".to_owned();
        for frame in 0..3 {
            let input =
                egui::RawInput { events: if frame == 0 { vec![] } else { vec![escape_key()] }, ..Default::default() };
            let mut output = ctx.run_ui(input, |ui| {
                keys.begin_frame(&ctx, false);
                let editor = ui.text_edit_singleline(&mut text);
                if frame == 0 {
                    editor.request_focus();
                }
                assert_eq!(keys.unhandled_escape(&ctx, false), frame == 2);
            });
            output.textures_delta.clear();
        }
    }

    #[test]
    fn consumed_escape_and_dismissed_overlays_do_not_close_the_panel() {
        let ctx = egui::Context::default();
        for overlay in [false, true] {
            let mut keys = State::default();
            let input = egui::RawInput { events: vec![escape_key()], ..Default::default() };
            let mut output = ctx.run_ui(input, |_| {
                keys.begin_frame(&ctx, overlay);
                if !overlay {
                    consume_esc(&ctx);
                }
                assert!(!keys.unhandled_escape(&ctx, false));
            });
            output.textures_delta.clear();
        }
    }
}
