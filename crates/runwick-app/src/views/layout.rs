//! Shared layout for headings whose controls must remain reachable in split panes.

pub(crate) fn title_and_actions(
    ui: &mut egui::Ui,
    title_min: f32,
    actions_width: f32,
    title: impl FnOnce(&mut egui::Ui),
    actions: impl FnOnce(&mut egui::Ui),
) {
    let width = ui.available_width();
    let gap = ui.spacing().item_spacing.x;
    if width >= title_min + actions_width + gap {
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(width - actions_width - gap);
                title(ui);
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), actions);
        });
    } else {
        ui.vertical(title);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Min).with_main_wrap(true), actions);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{CentralPanel, Context, RawInput, Rect, Vec2};

    #[test]
    fn narrow_heading_places_all_controls_below_wrapped_description() {
        for width in [224.0, 280.0, 320.0, 400.0] {
            let ctx = Context::default();
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(width, 600.0))),
                ..Default::default()
            };
            let mut bounds = Rect::NOTHING;
            let mut description = Rect::NOTHING;
            let mut buttons = Vec::new();
            let mut output = ctx.run_ui(input, |ui| {
                CentralPanel::default().show(ui, |ui| {
                    bounds = ui.available_rect_before_wrap();
                    title_and_actions(
                        ui,
                        280.0,
                        260.0,
                        |ui| {
                            ui.heading("Timeline");
                            description = ui
                                .add(
                                    egui::Label::new(
                                        "Sessions, pins, commits and collaboration records are grouped by date.",
                                    )
                                    .wrap(),
                                )
                                .rect;
                        },
                        |ui| {
                            for label in ["Previous week", "Next week", "Today"] {
                                buttons.push(ui.button(label).rect);
                            }
                        },
                    );
                });
            });
            output.textures_delta.clear();
            for button in buttons {
                assert!(button.top() >= description.bottom(), "{width}: {button:?} overlaps description");
                assert!(
                    button.left() >= bounds.left() && button.right() <= bounds.right() + 0.5,
                    "{width}: {button:?} outside {bounds:?}"
                );
            }
        }
    }

    #[test]
    fn wide_heading_keeps_controls_beside_title() {
        let ctx = Context::default();
        let mut title_rect = Rect::NOTHING;
        let mut action_rect = Rect::NOTHING;
        let mut output = ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(900.0, 600.0))),
                ..Default::default()
            },
            |ui| {
                CentralPanel::default().show(ui, |ui| {
                    title_and_actions(
                        ui,
                        280.0,
                        260.0,
                        |ui| title_rect = ui.heading("Timeline").rect,
                        |ui| action_rect = ui.button("Today").rect,
                    );
                });
            },
        );
        output.textures_delta.clear();
        assert!(action_rect.left() > title_rect.right());
        assert!(action_rect.top() < title_rect.bottom());
    }
}
