//! What a chat shows, as the CLI and the person write it, and the changes the windows have not
//! been told yet.

use runwick_core::Ts;
use runwick_core::api::chat::{Ask, AskEnd, Body, ChatItem, Delta, Grown, StepState, Turn};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

/// Items kept in memory; older ones are read from the records.
const KEEP_ITEMS: usize = 600;
const KEEP_BYTES: usize = 4 << 20;

pub struct Timeline {
    epoch: Uuid,
    since: Ts,
    items: Vec<ChatItem>,
    next: u64,
    rev: u64,
    turn: Turn,
    /// The revision the windows were told last, and what changed after it.
    told: u64,
    changed: BTreeSet<u64>,
    /// Answers that only grew: the length they had.
    grown: BTreeMap<u64, usize>,
}

impl Timeline {
    pub fn new() -> Self {
        Self {
            epoch: Uuid::new_v4(),
            since: runwick_core::now(),
            items: Vec::new(),
            next: 1,
            rev: 1,
            turn: Turn::Idle,
            told: 1,
            changed: BTreeSet::new(),
            grown: BTreeMap::new(),
        }
    }

    pub fn epoch(&self) -> Uuid {
        self.epoch
    }

    pub fn rev(&self) -> u64 {
        self.rev
    }

    pub fn since(&self) -> Ts {
        self.since
    }

    pub fn turn(&self) -> Turn {
        self.turn
    }

    pub fn items(&self) -> &[ChatItem] {
        &self.items
    }

    pub fn set_turn(&mut self, turn: Turn) {
        if self.turn != turn {
            self.turn = turn;
            self.rev += 1;
        }
    }

    /// Something else the windows see changed (the process started or ended).
    pub fn touch(&mut self) {
        self.rev += 1;
    }

    pub fn push(&mut self, body: Body) -> u64 {
        let begins = matches!(body, Body::Sent { .. });
        let id = self.next;
        self.next += 1;
        self.items.push(ChatItem { id, at: runwick_core::now(), body });
        self.changed.insert(id);
        self.rev += 1;
        if begins {
            self.trim();
        }
        id
    }

    pub fn note(&mut self, text: impl Into<String>, error: bool) {
        self.push(Body::Note { text: text.into(), error });
    }

    fn at(&self, id: u64) -> Option<usize> {
        self.items.binary_search_by_key(&id, |i| i.id).ok()
    }

    /// Change an item; `f` says whether it did.
    pub fn edit(&mut self, id: u64, f: impl FnOnce(&mut Body) -> bool) {
        if let Some(at) = self.at(id)
            && f(&mut self.items[at].body)
        {
            self.grown.remove(&id);
            self.changed.insert(id);
            self.rev += 1;
        }
    }

    /// More of an answer.
    pub fn grow(&mut self, id: u64, more: &str) {
        let Some(at) = self.at(id) else { return };
        let Body::Answer { text } = &mut self.items[at].body else { return };
        if more.is_empty() {
            return;
        }
        if !self.changed.contains(&id) {
            self.grown.entry(id).or_insert(text.len());
        }
        text.push_str(more);
        self.rev += 1;
    }

    /// The whole text of an answer that was written in parts.
    pub fn settle(&mut self, id: u64, whole: &str) {
        self.edit(id, |body| match body {
            Body::Answer { text } if text != whole => {
                *text = whole.to_string();
                true
            }
            _ => false,
        });
    }

    /// The question that waits longest for the person.
    pub fn open_ask(&self) -> Option<(&Ask, Ts)> {
        self.items.iter().find_map(|i| match &i.body {
            Body::Ask(ask) if ask.end.is_none() => Some((ask, i.at)),
            _ => None,
        })
    }

    /// A permission that waits; not a question with choices, which only the person can answer.
    pub fn open_permission(&self) -> Option<Uuid> {
        self.items.iter().find_map(|i| match &i.body {
            Body::Ask(ask) if ask.end.is_none() && ask.questions.is_empty() => Some(ask.id),
            _ => None,
        })
    }

    pub fn ask(&self, id: Uuid) -> Option<&Ask> {
        self.items.iter().find_map(|i| match &i.body {
            Body::Ask(ask) if ask.id == id => Some(ask),
            _ => None,
        })
    }

    pub fn end_ask(&mut self, id: Uuid, end: AskEnd, chosen: Vec<Vec<String>>) {
        let item = self.items.iter().find(|i| matches!(&i.body, Body::Ask(a) if a.id == id)).map(|i| i.id);
        let Some(item) = item else { return };
        self.edit(item, |body| match body {
            Body::Ask(ask) if ask.end.is_none() => {
                (ask.end, ask.chosen) = (Some(end), chosen);
                true
            }
            _ => false,
        });
    }

    /// Nothing goes on any more: what still seemed to has ended.
    pub fn close(&mut self) {
        let open: Vec<u64> = self
            .items
            .iter()
            .filter(|i| match &i.body {
                Body::Step { state, .. } => *state == StepState::Running,
                Body::Ask(ask) => ask.end.is_none(),
                _ => false,
            })
            .map(|i| i.id)
            .collect();
        for id in open {
            self.edit(id, |body| {
                match body {
                    Body::Step { state, .. } => *state = StepState::Failed,
                    Body::Ask(ask) => ask.end = Some(AskEnd::Gone),
                    _ => return false,
                }
                true
            });
        }
        self.set_turn(Turn::Idle);
    }

    /// Whether an answer was written after the last message that was sent.
    pub fn answered(&self) -> bool {
        self.items
            .iter()
            .rev()
            .take_while(|i| !matches!(i.body, Body::Sent { .. }))
            .any(|i| matches!(i.body, Body::Answer { .. }))
    }

    pub fn has_news(&self) -> bool {
        self.rev > self.told
    }

    /// What changed since the last call.
    pub fn news(&mut self, running: bool) -> Option<Delta> {
        if !self.has_news() {
            return None;
        }
        let changed = std::mem::take(&mut self.changed);
        let items = changed.iter().filter_map(|id| self.at(*id)).map(|at| self.items[at].clone()).collect();
        let grown = std::mem::take(&mut self.grown)
            .into_iter()
            .filter_map(|(id, from)| match &self.items[self.at(id)?].body {
                Body::Answer { text } => Some(Grown { id, from, text: text[from..].to_string() }),
                _ => None,
            })
            .collect();
        let base = std::mem::replace(&mut self.told, self.rev);
        Some(Delta {
            epoch: self.epoch,
            base,
            rev: self.rev,
            running,
            turn: self.turn,
            since: self.since,
            first: self.items.first().map_or(self.next, |i| i.id),
            items,
            grown,
        })
    }

    /// Leave the oldest turns to the records. The records know them by time, so the list always
    /// begins with a message that was sent: nothing before it can be dated after it.
    fn trim(&mut self) {
        let mut bytes: usize = self.items.iter().map(size).sum();
        if self.items.len() <= KEEP_ITEMS && bytes <= KEEP_BYTES {
            return;
        }
        let mut begin = 0;
        for (at, item) in self.items.iter().enumerate() {
            if matches!(item.body, Body::Sent { .. }) {
                begin = at;
                if self.items.len() - at <= KEEP_ITEMS / 2 && bytes <= KEEP_BYTES / 2 {
                    break;
                }
            }
            bytes -= size(item);
        }
        self.items.drain(..begin);
        if let Some(first) = self.items.first() {
            self.since = first.at;
        }
        let first = self.items.first().map_or(self.next, |i| i.id);
        self.changed.retain(|id| *id >= first);
        self.grown.retain(|id, _| *id >= first);
    }
}

fn size(item: &ChatItem) -> usize {
    match &item.body {
        Body::Sent { text, .. } | Body::Answer { text } | Body::Note { text, .. } => text.len(),
        Body::Step { title, detail, output, .. } => title.len() + detail.len() + output.len(),
        Body::Ask(ask) => ask.text.len(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use runwick_core::api::chat::{ChatView, Mode};

    fn sent(text: &str) -> Body {
        Body::Sent { text: text.into(), by_runwick: false, images: 0 }
    }

    fn view(t: &Timeline) -> ChatView {
        ChatView {
            session_id: Uuid::nil(),
            mode: Mode::Chat,
            running: true,
            turn: t.turn(),
            epoch: t.epoch(),
            rev: t.rev(),
            since: Some(t.since()),
            items: t.items().to_vec(),
        }
    }

    #[test]
    fn a_window_that_follows_the_news_sees_the_same_list() {
        let mut t = Timeline::new();
        let mut window = view(&t);
        assert!(t.news(true).is_none());
        t.push(sent("안녕"));
        t.set_turn(Turn::Working);
        let a = t.push(Body::Answer { text: "반".into() });
        assert!(window.apply(&t.news(true).unwrap()));
        t.grow(a, "가워");
        // A second window comes while there is news: it must not count the growth twice.
        let mut late = view(&t);
        t.grow(a, "요");
        let news = t.news(true).unwrap();
        assert!(news.items.is_empty(), "an answer that only grew is not sent again");
        assert_eq!(news.grown[0].text, "가워요");
        assert!(window.apply(&news) && late.apply(&news));
        t.settle(a, "반가워요!");
        t.set_turn(Turn::Idle);
        let news = t.news(true).unwrap();
        assert!(window.apply(&news) && late.apply(&news));
        assert_eq!(window, view(&t));
        assert_eq!(late, view(&t));
    }

    #[test]
    fn closing_ends_what_was_open() {
        let mut t = Timeline::new();
        t.set_turn(Turn::Working);
        let step = t.push(Body::Step {
            title: "t".into(),
            detail: String::new(),
            output: String::new(),
            state: StepState::Running,
        });
        let ask = Ask {
            id: Uuid::new_v4(),
            title: "q".into(),
            text: String::new(),
            reason: None,
            always: None,
            questions: Vec::new(),
            end: None,
            chosen: Vec::new(),
        };
        let id = ask.id;
        t.push(Body::Ask(ask));
        assert_eq!(t.open_ask().map(|(a, _)| a.id), Some(id));
        t.close();
        assert_eq!(t.turn(), Turn::Idle);
        assert!(t.open_ask().is_none());
        assert_eq!(t.ask(id).unwrap().end, Some(AskEnd::Gone));
        let at = t.at(step).unwrap();
        assert!(matches!(t.items()[at].body, Body::Step { state: StepState::Failed, .. }));
        t.end_ask(id, AskEnd::Allowed, Vec::new());
        assert_eq!(t.ask(id).unwrap().end, Some(AskEnd::Gone), "an ended question is not answered again");
    }

    #[test]
    fn old_turns_go_to_the_records_whole() {
        let mut t = Timeline::new();
        let began = t.since();
        for n in 0..KEEP_ITEMS {
            t.push(if n % 5 == 0 { sent("m") } else { Body::Answer { text: "a".into() } });
        }
        assert_eq!(t.since(), began);
        let mut window = view(&t);
        t.news(true);
        t.push(sent("one more"));
        assert!(t.items().len() <= KEEP_ITEMS / 2 + 1 && t.items().len() > KEEP_ITEMS / 4, "{}", t.items().len());
        assert!(matches!(t.items()[0].body, Body::Sent { .. }));
        assert_eq!(t.since(), t.items()[0].at);
        assert!(window.apply(&t.news(true).unwrap()));
        assert_eq!(window, view(&t));
    }

    #[test]
    fn one_huge_turn_is_kept() {
        let mut t = Timeline::new();
        t.push(sent("first"));
        let a = t.push(Body::Answer { text: String::new() });
        t.grow(a, &"x".repeat(KEEP_BYTES + 1));
        t.push(sent("second"));
        assert_eq!(t.items().len(), 1, "only the new message is left; the huge turn is in the records");
        let b = t.push(Body::Answer { text: "y".repeat(KEEP_BYTES + 1) });
        assert!(t.at(b).is_some());
    }
}
