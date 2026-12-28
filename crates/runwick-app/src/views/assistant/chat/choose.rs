//! A question of the CLI with choices: buttons, and a line to write another answer.

use crate::App;
use crate::icons;
use crate::terminal::verify;
use crate::theme::{self, c, font, icon_font, medium, ty};
use egui::{Align2, CornerRadius, Frame, Margin, Rect, RichText, Sense, Stroke, StrokeKind, UiBuilder, Vec2, pos2};
use runwick_core::api::chat::{Answer, Ask, ChatAnswer, Question};
use runwick_core::api::sessions::{SessionId, Tool};
use uuid::Uuid;

/// Until it was drawn once.
const GUESS: f32 = 180.0;

/// What the person has picked so far.
#[derive(Default)]
pub struct State {
    ask: Option<Uuid>,
    picked: Vec<Vec<usize>>,
    written: Vec<String>,
    pub(super) sent: bool,
    height: Option<f32>,
}

impl State {
    fn begin(&mut self, ask: &Ask) {
        if self.ask != Some(ask.id) {
            let n = ask.questions.len();
            *self = Self {
                ask: Some(ask.id),
                picked: vec![Vec::new(); n],
                written: vec![String::new(); n],
                ..Self::default()
            };
        }
    }

    pub fn height(&self, ask: &Ask) -> f32 {
        self.height.filter(|_| self.ask == Some(ask.id)).unwrap_or(GUESS)
    }

    fn pick(&mut self, q: usize, choice: usize, multiple: bool) {
        let picked = &mut self.picked[q];
        if let Some(at) = picked.iter().position(|p| *p == choice) {
            picked.remove(at);
            return;
        }
        if !multiple {
            picked.clear();
            self.written[q].clear();
        }
        picked.push(choice);
        picked.sort_unstable();
    }

    /// What was picked and written for each question; `None` while one has no answer.
    fn answers(&self, questions: &[Question]) -> Option<Vec<Vec<String>>> {
        let answer = |(i, q): (usize, &Question)| {
            let written = self.written[i].trim();
            let picked = self.picked[i].iter().filter_map(|p| q.choices.get(*p)).map(|c| c.label.clone());
            // A written answer takes the place of the choice where only one counts.
            let mut all: Vec<String> = if q.multiple || written.is_empty() { picked.collect() } else { Vec::new() };
            all.extend((!written.is_empty()).then(|| written.to_string()));
            (!all.is_empty()).then_some(all)
        };
        questions.iter().enumerate().map(answer).collect()
    }

    pub fn show(&mut self, app: &mut App, ui: &mut egui::Ui, rect: Rect, session: SessionId, tool: Tool, ask: &Ask) {
        self.begin(ask);
        let mut reply = None;
        ui.painter().rect_filled(rect, 0.0, c::panel());
        ui.painter().hline(rect.x_range(), rect.top() + 0.5, Stroke::new(1.0, c::line()));
        let mut child = ui.new_child(UiBuilder::new().max_rect(rect).id_salt(("choose", ask.id)));
        child.set_clip_rect(rect.intersect(ui.clip_rect()));
        let drawn = egui::ScrollArea::vertical().auto_shrink([false, false]).show(&mut child, |ui| {
            Frame::new().inner_margin(Margin::symmetric(14, 10)).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 6.0;
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let (dot, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                    ui.painter().circle_filled(dot.center(), 3.5, c::ember());
                    let who = format!("{}가 물어요", tool.label());
                    ui.label(RichText::new(who).font(medium(ty::SMALL)).color(c::ember()));
                });
                for (i, q) in ask.questions.iter().enumerate() {
                    ui.push_id(i, |ui| self.question(ui, i, q));
                }
                ui.add_space(2.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let answers = self.answers(&ask.questions).filter(|_| !self.sent);
                    let send = ui.add_enabled_ui(answers.is_some(), |ui| theme::primary_button(ui, "보내기")).inner;
                    verify::target("assistant:choice:send", send.rect);
                    if send.clicked() {
                        reply = answers.map(Answer::Choose);
                    }
                    let skip = ui.add_enabled_ui(!self.sent, |ui| theme::secondary_button(ui, "답하지 않기")).inner;
                    verify::target("assistant:choice:skip", skip.rect);
                    if skip.clicked() {
                        reply = Some(Answer::Deny);
                    }
                });
            });
        });
        let height = drawn.content_size.y.ceil();
        if self.height != Some(height) {
            self.height = Some(height);
            ui.ctx().request_repaint();
        }
        if let Some(answer) = reply {
            self.sent = true;
            super::answer(app, ChatAnswer { session_id: session, ask: ask.id, answer });
        }
    }

    fn question(&mut self, ui: &mut egui::Ui, i: usize, q: &Question) {
        ui.add(egui::Label::new(RichText::new(&q.text).font(medium(13.5)).color(c::text_strong())).wrap());
        for (n, choice) in q.choices.iter().enumerate() {
            let on = self.picked[i].contains(&n);
            let label = choice_row(ui, on, q.multiple, &choice.label, &choice.description);
            verify::target(&format!("assistant:choice:{i}:{n}"), label.rect);
            if label.clicked() && !self.sent {
                self.pick(i, n, q.multiple);
            }
        }
        let hint = if q.choices.is_empty() { "답 쓰기" } else { "직접 쓰기" };
        let write = egui::TextEdit::singleline(&mut self.written[i])
            .font(font(13.0))
            .password(q.secret)
            .margin(Margin::symmetric(10, 6))
            .desired_width(f32::INFINITY)
            .hint_text(RichText::new(hint).font(font(13.0)).color(c::text_3()));
        if ui.add_enabled(!self.sent, write).changed() && !q.multiple && !self.written[i].trim().is_empty() {
            self.picked[i].clear();
        }
    }
}

fn choice_row(ui: &mut egui::Ui, on: bool, multiple: bool, label: &str, description: &str) -> egui::Response {
    let width = ui.available_width();
    let room = (width - 44.0).max(1.0);
    let name = ui.painter().layout(label.to_string(), medium(13.0), c::text_strong(), room);
    let about = (!description.trim().is_empty())
        .then(|| ui.painter().layout(description.to_string(), font(ty::SMALL), c::text_2(), room));
    let high = name.size().y + about.as_ref().map_or(0.0, |g| 2.0 + g.size().y);
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, high + 14.0), Sense::click());
    let role = if multiple { egui::Role::CheckBox } else { egui::Role::RadioButton };
    response.widget_info(|| egui::WidgetInfo::selected(role, true, on, label));
    let hot = response.hovered() || response.has_focus();
    let fill = if hot { c::control() } else { c::row() };
    let line = if on { c::ember() } else { c::line_strong() };
    ui.painter().rect(rect, CornerRadius::same(8), fill, Stroke::new(1.0, line), StrokeKind::Inside);
    let mark = match (multiple, on) {
        (true, true) => icons::SQUARE_CHECK,
        (true, false) => icons::SQUARE,
        (false, true) => icons::CIRCLE_DOT,
        (false, false) => icons::CIRCLE,
    };
    let color = if on { c::ember() } else { c::text_3() };
    ui.painter().text(pos2(rect.left() + 18.0, rect.center().y), Align2::CENTER_CENTER, mark, icon_font(14.0), color);
    let at = pos2(rect.left() + 34.0, rect.top() + 7.0);
    let below = at + egui::vec2(0.0, name.size().y + 2.0);
    ui.painter().galley(at, name, c::text_strong());
    if let Some(about) = about {
        ui.painter().galley(below, about, c::text_2());
    }
    theme::focus_ring(ui, &response, CornerRadius::same(8));
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use runwick_core::api::chat::Choice;

    #[test]
    fn every_question_needs_an_answer_and_one_choice_replaces_another() {
        let choice = |label: &str| Choice { label: label.into(), description: String::new() };
        let question = |multiple| Question {
            text: "?".into(),
            choices: vec![choice("가"), choice("나")],
            multiple,
            secret: false,
        };
        let ask = Ask {
            id: Uuid::new_v4(),
            title: String::new(),
            text: String::new(),
            reason: None,
            always: None,
            questions: vec![question(false), question(true)],
            end: None,
            chosen: Vec::new(),
        };
        let mut st = State::default();
        st.begin(&ask);
        st.pick(0, 0, false);
        st.pick(0, 1, false);
        assert_eq!(st.answers(&ask.questions), None, "the second question has no answer yet");
        st.pick(1, 1, true);
        st.pick(1, 0, true);
        let words = |w: &[&str]| w.iter().map(|w| w.to_string()).collect::<Vec<_>>();
        assert_eq!(st.answers(&ask.questions), Some(vec![words(&["나"]), words(&["가", "나"])]));
        st.written = vec![" 다 ".into(), "라".into()];
        assert_eq!(st.answers(&ask.questions), Some(vec![words(&["다"]), words(&["가", "나", "라"])]));
        st.pick(1, 0, true);
        assert_eq!(st.picked[1], [1], "pressed again, it is not picked any more");
        let next = Ask { id: Uuid::new_v4(), ..ask.clone() };
        st.begin(&next);
        assert_eq!(st.answers(&next.questions), None, "nothing is carried over to the next question");
    }
}
