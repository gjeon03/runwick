//! The chat of a conversation with an AI CLI: the window has the input box, and the CLI runs without
//! a terminal screen, in the mode in which it exchanges structured messages. Only Runwick windows
//! call these.
//!
//! A window reads a [`ChatView`] once and then follows [`EVENT_CHAT`]. What was said before
//! [`ChatView::since`] is in the records (`records.conversation_page` with `until`).

use crate::Ts;
use crate::api::sessions::SessionId;
use crate::method;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Event for windows only; its data is a [`ChatEvent`].
pub const EVENT_CHAT: &str = "chat.items";

/// How a conversation is run. The same conversation goes on in either; only one runs at a time.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Chat,
    Terminal,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Turn {
    /// Nothing is being answered: a message can be sent.
    #[default]
    Idle,
    Working,
    /// Asked to stop, and not stopped yet.
    Stopping,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StepState {
    Running,
    Done,
    Failed,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AskEnd {
    Allowed,
    Denied,
    /// The person chose among [`Ask::questions`].
    Answered,
    /// Nobody waits for the answer any more.
    Gone,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Choice {
    pub label: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Question {
    pub text: String,
    pub choices: Vec<Choice>,
    /// More than one choice may be picked.
    #[serde(default)]
    pub multiple: bool,
    /// The answer must not be shown while it is typed.
    #[serde(default)]
    pub secret: bool,
}

/// What the CLI asks the person before it goes on.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Ask {
    pub id: Uuid,
    /// One line: what it wants to do.
    pub title: String,
    /// All of what would be done, never shortened.
    pub text: String,
    /// Why, in the words of the AI.
    #[serde(default)]
    pub reason: Option<String>,
    /// What [`Answer::AllowAlways`] would allow from now on; `None` when it is not offered.
    #[serde(default)]
    pub always: Option<String>,
    /// Not empty: a question with choices, not a permission.
    #[serde(default)]
    pub questions: Vec<Question>,
    /// `None` while it waits.
    #[serde(default)]
    pub end: Option<AskEnd>,
    /// What was chosen, for [`AskEnd::Answered`].
    #[serde(default)]
    pub chosen: Vec<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Body {
    /// Sent to the AI, by the person or (`by_runwick`) by Runwick on behalf of another session.
    Sent {
        text: String,
        #[serde(default)]
        by_runwick: bool,
        /// How many images went with it.
        #[serde(default)]
        images: u32,
    },
    Answer {
        text: String,
    },
    /// Something the AI did: a command, a file, a search.
    Step {
        title: String,
        /// The command or the parameters, possibly shortened.
        detail: String,
        /// The beginning of what came back.
        #[serde(default)]
        output: String,
        state: StepState,
    },
    Ask(Ask),
    /// A line of Runwick itself.
    Note {
        text: String,
        #[serde(default)]
        error: bool,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChatItem {
    /// Rises through the conversation; never used twice while [`ChatView::epoch`] is the same.
    pub id: u64,
    pub at: Ts,
    pub body: Body,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChatView {
    pub session_id: SessionId,
    pub mode: Mode,
    /// A process runs for this conversation, in either mode.
    pub running: bool,
    pub turn: Turn,
    /// Names the list of `items`; a new one starts with another epoch.
    pub epoch: Uuid,
    /// Counts the changes of the list.
    pub rev: u64,
    /// The items begin here; everything before is in the records. `None`: there are no items and
    /// the records have it all.
    pub since: Option<Ts>,
    pub items: Vec<ChatItem>,
}

/// Text that an answer grew by. `from` is the length in bytes it had before.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Grown {
    pub id: u64,
    pub from: usize,
    pub text: String,
}

/// The changes of a list from revision `base` to `rev`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Delta {
    pub epoch: Uuid,
    pub base: u64,
    pub rev: u64,
    pub running: bool,
    pub turn: Turn,
    pub since: Ts,
    /// Items with a smaller id left the list.
    pub first: u64,
    /// New items, and items that changed, whole.
    pub items: Vec<ChatItem>,
    pub grown: Vec<Grown>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChatEvent {
    pub session_id: SessionId,
    /// `None`: read the [`ChatView`] again.
    pub delta: Option<Delta>,
}

impl ChatView {
    /// Apply the changes of an event. False when they do not continue this view, which then has
    /// to be read again.
    pub fn apply(&mut self, delta: &Delta) -> bool {
        if delta.epoch != self.epoch || delta.base > self.rev {
            return false;
        }
        if delta.rev <= self.rev {
            return true;
        }
        self.items.retain(|i| i.id >= delta.first);
        for item in &delta.items {
            match self.items.binary_search_by_key(&item.id, |i| i.id) {
                Ok(at) => self.items[at] = item.clone(),
                Err(at) => self.items.insert(at, item.clone()),
            }
        }
        for grown in &delta.grown {
            let Ok(at) = self.items.binary_search_by_key(&grown.id, |i| i.id) else { return false };
            let Body::Answer { text } = &mut self.items[at].body else { return false };
            // The view may already have a part of it: it was read after the changes began.
            if !text.is_char_boundary(grown.from) {
                return false;
            }
            text.truncate(grown.from);
            text.push_str(&grown.text);
        }
        (self.rev, self.turn, self.since) = (delta.rev, delta.turn, Some(delta.since));
        self.running = delta.running;
        true
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatRef {
    pub session_id: SessionId,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub session_id: SessionId,
    /// May be empty when there are images.
    pub text: String,
    #[serde(default)]
    pub images: Vec<ChatImage>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChatImage {
    /// One of [`IMAGE_TYPES`].
    pub media_type: String,
    /// The file in base64.
    pub data: String,
}

pub const IMAGE_TYPES: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];

/// All images of a message together, as files: in base64 they have to fit into one frame
/// ([`crate::wire::MAX_FRAME`]). Other limits are left to the CLIs, which say what they refuse.
pub const MAX_IMAGES_TOTAL: usize = 11 * 1024 * 1024;

impl ChatImage {
    /// Bytes of the file.
    pub fn size(&self) -> usize {
        self.data.len() / 4 * 3 - self.data.bytes().rev().take_while(|b| *b == b'=').count().min(2)
    }

    fn valid(&self) -> bool {
        let text = self.data.trim_end_matches('=');
        IMAGE_TYPES.contains(&self.media_type.as_str())
            && !text.is_empty()
            && self.data.len().is_multiple_of(4)
            && self.data.len() - text.len() <= 2
            && text.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/'))
    }
}

/// Whether the images can be sent in one message; otherwise what to tell the person.
pub fn check_images(images: &[ChatImage]) -> Result<(), &'static str> {
    if !images.iter().all(ChatImage::valid) {
        return Err("보낼 수 없는 이미지예요");
    }
    if images.iter().map(ChatImage::size).sum::<usize>() > MAX_IMAGES_TOTAL {
        return Err("이미지가 너무 커요. 합쳐서 11MB까지 보낼 수 있어요");
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    Allow,
    /// Allow it and what [`Ask::always`] says.
    AllowAlways,
    Deny,
    /// For each of [`Ask::questions`] what was picked or written.
    Choose(Vec<Vec<String>>),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatAnswer {
    pub session_id: SessionId,
    /// [`Ask::id`].
    pub ask: Uuid,
    pub answer: Answer,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetMode {
    pub session_id: SessionId,
    pub mode: Mode,
    /// Size of the terminal, for [`Mode::Terminal`].
    pub cols: u16,
    pub rows: u16,
}

method!(ChatGet, "chat.get", ChatRef => ChatView);
// Starts the CLI when it does not run, with the conversation so far.
method!(ChatSend, "chat.send", ChatMessage => ());
method!(ChatAnswerAsk, "chat.answer", ChatAnswer => ());
// Stop the answer; the conversation stays open.
method!(ChatStop, "chat.stop", ChatRef => ());
method!(ChatMode, "chat.mode", SetMode => ChatView);

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(id: u64, text: &str) -> ChatItem {
        ChatItem { id, at: crate::now(), body: Body::Answer { text: text.into() } }
    }

    fn view(rev: u64, items: Vec<ChatItem>) -> ChatView {
        ChatView {
            session_id: Uuid::nil(),
            mode: Mode::Chat,
            running: true,
            turn: Turn::Idle,
            epoch: Uuid::nil(),
            rev,
            since: None,
            items,
        }
    }

    fn delta(base: u64, rev: u64) -> Delta {
        let (items, grown) = (Vec::new(), Vec::new());
        let (running, turn, since) = (true, Turn::Working, crate::now());
        Delta { epoch: Uuid::nil(), base, rev, running, turn, since, first: 0, items, grown }
    }

    fn texts(view: &ChatView) -> Vec<&str> {
        view.items.iter().map(|i| if let Body::Answer { text } = &i.body { text.as_str() } else { "" }).collect()
    }

    #[test]
    fn a_view_follows_the_changes() {
        let mut v = view(1, vec![answer(1, "가"), answer(2, "나")]);
        let grown = vec![Grown { id: 2, from: 3, text: "다".into() }];
        assert!(v.apply(&Delta { items: vec![answer(3, "라")], grown, first: 2, ..delta(1, 4) }));
        assert_eq!(texts(&v), ["나다", "라"]);
        assert_eq!((v.rev, v.turn), (4, Turn::Working));
    }

    #[test]
    fn a_view_read_in_the_middle_of_the_changes_is_not_changed_twice() {
        // Read at revision 3, when the first part of the growth was already in it.
        let mut v = view(3, vec![answer(1, "한글 ab")]);
        let grown = vec![Grown { id: 1, from: 7, text: "abcd".into() }];
        assert!(v.apply(&Delta { grown: grown.clone(), ..delta(1, 5) }));
        assert_eq!(texts(&v), ["한글 abcd"]);
        assert!(v.apply(&Delta { items: vec![answer(1, "old")], ..delta(1, 5) }), "already known: nothing to do");
        assert_eq!(texts(&v), ["한글 abcd"]);
    }

    #[test]
    fn changes_that_do_not_continue_the_view_are_refused() {
        let mut v = view(3, vec![answer(1, "가나")]);
        assert!(!v.apply(&delta(4, 6)), "something between was missed");
        assert!(!v.apply(&Delta { epoch: Uuid::from_u128(1), ..delta(3, 4) }), "another list");
        let inside_a_letter = vec![Grown { id: 1, from: 4, text: "x".into() }];
        assert!(!v.apply(&Delta { grown: inside_a_letter, ..delta(3, 4) }));
        let unknown = vec![Grown { id: 9, from: 0, text: "x".into() }];
        assert!(!v.apply(&Delta { grown: unknown, ..delta(3, 4) }));
    }

    #[test]
    fn bodies_survive_the_wire() {
        let ask = Ask {
            id: Uuid::nil(),
            title: "명령 실행".into(),
            text: "touch a".into(),
            reason: None,
            always: None,
            questions: Vec::new(),
            end: Some(AskEnd::Gone),
            chosen: Vec::new(),
        };
        for body in [
            Body::Sent { text: "안녕".into(), by_runwick: false, images: 0 },
            Body::Step { title: "t".into(), detail: "d".into(), output: String::new(), state: StepState::Running },
            Body::Ask(ask),
            Body::Note { text: "멈췄어요".into(), error: false },
        ] {
            let item = ChatItem { id: 1, at: crate::now(), body };
            let back: ChatItem = serde_json::from_value(serde_json::to_value(&item).unwrap()).unwrap();
            assert_eq!(back, item);
        }
    }

    #[test]
    fn check_images_keeps_the_limits() {
        let image = |bytes: usize| ChatImage { media_type: "image/png".into(), data: "AAAA".repeat(bytes / 3) };
        const MIB: usize = 1024 * 1024;
        assert_eq!(check_images(&vec![image(3000); 30]), Ok(()), "their number is not limited here");
        assert_eq!(check_images(&[image(MAX_IMAGES_TOTAL)]), Ok(()));
        assert!(check_images(&[image(6 * MIB), image(6 * MIB)]).is_err());
        let of = |media_type: &str, data: &str| ChatImage { media_type: media_type.into(), data: data.into() };
        assert!(check_images(&[of("image/svg+xml", "AAAA")]).is_err());
        for bad in ["", "AAA", "A===", "A\nAA", "한글"] {
            assert!(check_images(&[of("image/png", bad)]).is_err(), "{bad:?}");
        }
        assert_eq!((of("image/png", "AAAA").size(), of("image/png", "AA==").size()), (3, 1));
        // The largest message still fits into a frame, with its text.
        assert!(MAX_IMAGES_TOTAL.div_ceil(3) * 4 + MIB < crate::wire::MAX_FRAME);
    }
}
