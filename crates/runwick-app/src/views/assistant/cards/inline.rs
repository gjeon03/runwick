//! Cards inside the dialogue: what the assistant did stands below the answer that tells of it.
//! A card that waits for the person stays in the strip, where it is always in sight.

use super::{Act, list, row};
use crate::App;
use crate::theme::{c, size};
use egui::{Frame, Margin, Stroke};
use runwick_core::Ts;
use runwick_core::api::assistant::{Card, CardKind, CardStatus};
use runwick_core::api::records::{ConversationPage, Role};

/// Places of a list until `더 보기`.
const PLACES: usize = 5;

/// The cards of a page of the dialogue, oldest first: those before its first message, then those
/// below each message. A card belongs to the last thing the person said before it and stands at
/// the end of that turn, below the whole answer. Every card is on one page only: the one that was
/// the newest when it was made. Of several lists in a turn only the last is shown, as the
/// assistant looks around before it answers.
pub fn placed<'a>(page: &ConversationPage, cards: &'a [Card]) -> Vec<Vec<&'a Card>> {
    let said: Vec<_> = page.messages.iter().map(|m| (m.role == Role::User, m.at)).collect();
    place(&said, page.has_older, page.next_at, cards)
}

/// [`placed`] for any list of what was said: whether the person said it, and when.
pub fn place<'a>(
    said: &[(bool, Option<Ts>)],
    has_older: bool,
    next_at: Option<Ts>,
    cards: &'a [Card],
) -> Vec<Vec<&'a Card>> {
    let mut slots: Vec<Vec<&Card>> = vec![Vec::new(); said.len() + 1];
    let first = said.first().and_then(|(_, at)| *at).filter(|_| has_older);
    for card in cards.iter().rev().filter(|c| c.status != CardStatus::Waiting) {
        let made = card.created_at;
        if next_at.is_some_and(|next| made >= next) || first.is_some_and(|first| made < first) {
            continue;
        }
        let asked = said.iter().rposition(|(mine, at)| *mine && at.is_some_and(|at| at <= made));
        let turn = asked.map_or(0, |i| i + 1);
        let end = said[turn..].iter().position(|(mine, _)| *mine).map_or(said.len(), |n| turn + n);
        let slot = &mut slots[end];
        if card.kind == CardKind::Results {
            slot.retain(|c| c.kind != CardKind::Results);
        }
        slot.push(card);
    }
    slots
}

/// Draw the cards of one place of the dialogue. `all` are the conversation's cards.
pub fn show(app: &mut App, ui: &mut egui::Ui, cards: &[&Card], all: &[Card]) {
    if cards.is_empty() {
        return;
    }
    let mut acts = Vec::new();
    let frame = Frame::new()
        .outer_margin(Margin { left: 12, right: 12, top: 2, bottom: 8 })
        .inner_margin(Margin::symmetric(0, 3))
        .corner_radius(size::RADIUS)
        .fill(c::panel())
        .stroke(Stroke::new(1.0, c::line()));
    frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 0.0;
        for card in cards {
            let name = format!("assistant:inline:{}", card.id);
            if card.kind != CardKind::Results {
                row(app, ui, &name, card, &mut acts);
                continue;
            }
            let open = app.feat.assistant.strip.open.contains(&card.id);
            let hidden = card.items.len().saturating_sub(PLACES);
            list(app, ui, &name, card, if open { card.items.len() } else { PLACES }, &mut acts);
            if hidden > 0 {
                let label = if open { "접기".to_string() } else { format!("{hidden}개 더 보기") };
                if super::wide_button(app, ui, (card.id, "more"), format!("{name}:more"), &label, "찾은 곳을 모두 봐요")
                {
                    acts.push(Act::More(card.id));
                }
            }
        }
    });
    for act in acts {
        super::apply(app, all, act);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::assistant::cards::tests::card;
    use runwick_core::api::records::ConversationMessage;

    fn at(minute: i64) -> Ts {
        Ts::UNIX_EPOCH + chrono::Duration::minutes(minute)
    }

    fn page(said: &[(Role, i64)], has_older: bool, next: Option<i64>) -> ConversationPage {
        let message = |(seq, (role, minute)): (usize, &(Role, i64))| ConversationMessage {
            seq: seq as i64,
            id: uuid::Uuid::now_v7(),
            role: *role,
            text: String::new(),
            truncated: false,
            at: Some(at(*minute)),
        };
        ConversationPage { messages: said.iter().enumerate().map(message).collect(), has_older, next_at: next.map(at) }
    }

    /// The summaries of the cards in each slot. `cards` are oldest first.
    fn slots(page: &ConversationPage, cards: &[(i64, CardKind, &str)]) -> Vec<Vec<String>> {
        let cards: Vec<Card> = cards
            .iter()
            .rev()
            .map(|(minute, kind, summary)| Card { created_at: at(*minute), ..card(*kind, CardStatus::Done, summary) })
            .collect();
        placed(page, &cards).iter().map(|slot| slot.iter().map(|c| c.summary.clone()).collect()).collect()
    }

    #[test]
    fn a_card_stands_at_the_end_of_its_turn() {
        use CardKind::{Delegate, Results};
        // The assistant speaks before and after it acts.
        let said = [(Role::User, 10), (Role::Assistant, 11), (Role::Assistant, 15), (Role::User, 20)];
        let cards = [
            (5, Delegate, "before all"),
            (12, Results, "looked"),
            (13, Delegate, "did"),
            (14, Results, "looked again"),
            (21, Delegate, "not answered yet"),
        ];
        let none = Vec::<String>::new;
        assert_eq!(
            slots(&page(&said, false, None), &cards),
            [
                vec!["before all".to_string()],
                none(),
                none(),
                vec!["did".into(), "looked again".into()],
                vec!["not answered yet".into()]
            ]
        );
    }

    #[test]
    fn every_card_is_on_exactly_one_page() {
        let said = [(Role::User, 10), (Role::Assistant, 20), (Role::Assistant, 30), (Role::User, 40)];
        let older = page(&said[..2], false, Some(30));
        let newer = page(&said[2..], true, None);
        for minute in 5..50 {
            let cards = [(minute, CardKind::Send, "c")];
            let on = |page| slots(page, &cards).into_iter().flatten().count();
            assert_eq!((on(&older), on(&newer)), if minute < 30 { (1, 0) } else { (0, 1) }, "{minute}");
        }
    }

    #[test]
    fn a_card_that_waits_stays_in_the_strip() {
        let waiting = Card { created_at: at(12), ..card(CardKind::SessionStop, CardStatus::Waiting, "?") };
        let page = page(&[(Role::User, 10)], false, None);
        assert!(placed(&page, &[waiting]).concat().is_empty());
    }
}
