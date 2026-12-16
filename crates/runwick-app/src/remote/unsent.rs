//! Input typed into a device's session while the device was unreachable ("보내지 않은 입력").
//! It is kept on this computer and never sent by itself: once the connection is back the
//! person sees the session's current state and chooses to send it or throw it away.

use crate::client::HostKey;
use runwick_core::api::sessions::{DraftDelivery, DraftInput, DraftPart, RunIdentity, SendDraft, SessionId};
use runwick_core::rpc::{RpcError, codes};
use std::collections::HashMap;
use uuid::Uuid;

pub type Key = (HostKey, SessionId);

#[derive(Debug, Clone, PartialEq)]
pub struct Held {
    /// What was typed, with `\n` for Enter.
    pub text: String,
    pastes: Vec<std::ops::Range<usize>>,
    pub run: Option<RunIdentity>,
    pub state: State,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    Editing(Option<String>),
    ConfirmPaste,
    Sending { attempt: Uuid },
    Written,
    Dropped,
    Uncertain,
    Unsupported,
}

impl State {
    pub fn finished(&self) -> bool {
        matches!(self, Self::Written | Self::Dropped)
    }
}

#[derive(Default)]
pub struct Unsent {
    held: HashMap<Key, Held>,
    // Last run actually displayed in an attached terminal, retained across a disconnect.
    observed: HashMap<Key, RunIdentity>,
}

/// What a typed key does to the held text.
#[derive(Debug, Clone, PartialEq)]
pub enum Typed {
    Text(String),
    Paste(String),
    Backspace,
    Enter,
}

/// Keys and text from one frame's events that count as typing.
pub fn typed(events: Vec<egui::Event>, composing: bool) -> Vec<Typed> {
    let mut out = Vec::new();
    for ev in &crate::terminal::order_ime_keys(events, composing) {
        match ev {
            egui::Event::Text(t) if t == "\n" || t == "\r" => {}
            egui::Event::Text(t) if t.contains(['\n', '\r']) => out.push(Typed::Paste(t.clone())),
            egui::Event::Text(t) => out.push(Typed::Text(t.clone())),
            egui::Event::Paste(t) => out.push(Typed::Paste(t.clone())),
            egui::Event::Ime(egui::ImeEvent::Commit(t)) if !t.is_empty() && t != "\n" && t != "\r" => {
                out.push(if t.contains(['\n', '\r']) { Typed::Paste(t.clone()) } else { Typed::Text(t.clone()) })
            }
            egui::Event::Key { key: egui::Key::Backspace, pressed: true, modifiers, .. } if !modifiers.command => {
                out.push(Typed::Backspace)
            }
            egui::Event::Key { key: egui::Key::Enter, pressed: true, modifiers, .. } if !modifiers.command => {
                out.push(Typed::Enter)
            }
            _ => {}
        }
    }
    out
}

impl Unsent {
    pub fn observe(&mut self, key: Key, run: Option<RunIdentity>) {
        if let Some(run) = run {
            self.observed.insert(key, run);
        } else {
            self.observed.remove(&key);
        }
    }

    /// Add keys typed while disconnected. Returns true when something changed.
    pub fn capture(&mut self, key: Key, keys: &[Typed]) -> bool {
        if keys.is_empty() {
            return false;
        }
        let new = || Held {
            text: String::new(),
            pastes: Vec::new(),
            run: self.observed.get(&key).copied(),
            state: State::Editing(None),
        };
        let h = self.held.entry(key).or_insert_with(new);
        if h.state.finished() {
            *h = new();
        }
        if !matches!(h.state, State::Editing(_)) {
            return false;
        }
        for k in keys {
            match k {
                Typed::Text(t) => h.text.push_str(t),
                Typed::Paste(t) => {
                    let start = h.text.len();
                    h.text.push_str(t);
                    if start < h.text.len() {
                        h.pastes.push(start..h.text.len());
                    }
                }
                Typed::Enter => h.text.push('\n'),
                Typed::Backspace => {
                    h.text.pop();
                    if let Some(last) = h.pastes.last_mut() {
                        last.end = last.end.min(h.text.len());
                        if last.start == last.end {
                            h.pastes.pop();
                        }
                    }
                }
            }
        }
        if h.text.is_empty() {
            self.held.remove(&key);
        }
        true
    }

    pub fn get(&self, key: &Key) -> Option<&Held> {
        self.held.get(key)
    }

    /// Only an explicit click on the same, freshly attached run creates a request.
    pub fn begin(&mut self, key: &Key, current: Option<RunIdentity>) -> Option<SendDraft> {
        let h = self.held.get_mut(key)?;
        let run = h.run?;
        if !matches!(h.state, State::Editing(_) | State::ConfirmPaste) || Some(run) != current {
            return None;
        }
        let attempt = Uuid::new_v4();
        let text = if h.pastes.is_empty() {
            DraftInput::Keys(h.text.clone())
        } else {
            let mut parts = Vec::new();
            let mut start = 0;
            for range in &h.pastes {
                if start < range.start {
                    parts.push(DraftPart::Keys(h.text[start..range.start].to_owned()));
                }
                parts.push(DraftPart::Paste(h.text[range.clone()].to_owned()));
                start = range.end;
            }
            if start < h.text.len() {
                parts.push(DraftPart::Keys(h.text[start..].to_owned()));
            }
            DraftInput::Mixed { parts, confirm_lines: h.state == State::ConfirmPaste }
        };
        h.state = State::Sending { attempt };
        Some(SendDraft { id: key.1, run, attempt, text })
    }

    pub fn finish(&mut self, key: &Key, attempt: Uuid, result: Result<DraftDelivery, RpcError>) {
        let Some(h) = self.held.get_mut(key) else { return };
        if h.state != (State::Sending { attempt }) {
            return;
        }
        h.state = match result {
            Ok(DraftDelivery::Written) => State::Written,
            Ok(DraftDelivery::ConfirmPaste) => State::ConfirmPaste,
            Ok(DraftDelivery::Rejected(reason)) => State::Editing(Some(reason)),
            Err(e) if e.code == codes::UNKNOWN_METHOD => State::Unsupported,
            Err(e) if matches!(e.code.as_str(), codes::DENIED | codes::INVALID) => State::Editing(Some(e.message)),
            _ => State::Uncertain,
        };
    }

    pub fn discard(&mut self, key: &Key) {
        if let Some(h) = self.held.get_mut(key)
            && !matches!(h.state, State::Sending { .. })
        {
            h.text.clear();
            h.pastes.clear();
            h.state = State::Dropped;
        }
    }

    pub fn dismiss(&mut self, key: &Key) {
        if self.held.get(key).is_some_and(|h| h.state.finished()) {
            self.held.remove(key);
        }
    }

    /// Forget everything for a device (it was removed).
    pub fn forget_host(&mut self, host: HostKey) {
        self.held.retain(|(h, _), _| *h != host);
        self.observed.retain(|(h, _), _| *h != host);
    }
}

/// One line for display: Enter shown as ⏎, long text cut in the middle.
pub fn preview(text: &str) -> String {
    // The banner redraws every frame. Inspect only the displayed ends of a large paste.
    let prefix = text.chars().take(81).collect::<String>().replace('\n', " ⏎ ");
    if prefix.chars().count() <= 80 {
        return prefix.trim_end().to_owned();
    }
    let head: String = prefix.chars().take(50).collect();
    let reversed = text.chars().rev().take(24).collect::<String>().replace('\n', " ⏎ ");
    let last: Vec<_> = reversed.chars().take(24).collect();
    let tail: String = last.into_iter().rev().collect();
    format!("{head} … {tail}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn key() -> Key {
        (HostKey::Device(Uuid::now_v7()), Uuid::now_v7())
    }

    #[test]
    fn input_while_disconnected_is_held_and_never_sent_by_itself() {
        let mut u = Unsent::default();
        let k = key();
        let run = Some(RunIdentity { instance: Uuid::new_v4(), seq: 1 });
        u.observe(k, run);
        let ev = [
            egui::Event::Text("통합 테스트도".into()),
            egui::Event::Ime(egui::ImeEvent::Commit(" 같이".into())),
            egui::Event::Text(" 돌려줘x".into()),
            egui::Event::Key {
                key: egui::Key::Backspace,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            },
            egui::Event::Key {
                key: egui::Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            },
        ];
        assert!(u.capture(k, &typed(ev.into(), false)));
        assert_eq!(u.get(&k).unwrap().text, "통합 테스트도 같이 돌려줘\n");
        // Re-observing the run on reconnect never creates a send attempt.
        u.observe(k, run);
        assert_eq!(u.get(&k).unwrap().state, State::Editing(None));
        assert_eq!(preview(&u.get(&k).unwrap().text), "통합 테스트도 같이 돌려줘 ⏎");
        let req = u.begin(&k, run).unwrap();
        assert_eq!(req.text, DraftInput::Keys("통합 테스트도 같이 돌려줘\n".into()));
        assert!(u.begin(&k, run).is_none());
        u.finish(&k, req.attempt, Ok(DraftDelivery::Written));
        assert_eq!(u.get(&k).unwrap().state, State::Written);
        u.dismiss(&k);
        assert!(u.get(&k).is_none());
    }

    #[test]
    fn discarded_drafts_cannot_be_sent_and_erasing_everything_forgets() {
        let mut u = Unsent::default();
        let k = key();
        u.capture(k, &[Typed::Text("rm".into())]);
        u.discard(&k);
        assert!(u.begin(&k, None).is_none());
        assert_eq!(u.get(&k).unwrap().text, "");
        // Typing again starts a new draft.
        u.capture(k, &[Typed::Text("ls".into())]);
        assert_eq!(u.get(&k).unwrap().text, "ls");
        u.capture(k, &[Typed::Backspace, Typed::Backspace]);
        assert!(u.get(&k).is_none());
        u.capture(k, &[Typed::Text("x".into())]);
        u.forget_host(k.0);
        assert!(u.get(&k).is_none());
        assert!(!u.capture(k, &[]));
    }

    #[test]
    fn an_attempt_waits_for_the_writer_and_uncertain_text_can_only_be_copied_or_discarded() {
        let mut u = Unsent::default();
        let k = key();
        let run = RunIdentity { instance: Uuid::new_v4(), seq: 1 };
        u.observe(k, Some(run));
        u.capture(k, &[Typed::Text("원문".into()), Typed::Enter]);
        assert!(u.begin(&k, Some(RunIdentity { seq: 2, ..run })).is_none());
        assert!(u.begin(&k, Some(RunIdentity { instance: Uuid::new_v4(), ..run })).is_none());
        let request = u.begin(&k, Some(run)).unwrap();
        assert!(matches!(u.get(&k).unwrap().state, State::Sending { .. }));
        assert!(u.begin(&k, Some(run)).is_none());
        u.finish(&k, request.attempt, Ok(DraftDelivery::Rejected("입력권이 바뀌었어요".into())));
        let request = u.begin(&k, Some(run)).unwrap();
        u.finish(&k, request.attempt, Err(RpcError::new(codes::DISCONNECTED, "응답 유실")));
        assert_eq!(u.get(&k).unwrap().text, "원문\n");
        assert_eq!(u.get(&k).unwrap().state, State::Uncertain);
        assert!(!u.capture(k, &[Typed::Text("추가".into())]));
        assert!(u.begin(&k, Some(run)).is_none());
        u.discard(&k);
        assert_eq!(u.get(&k).unwrap().state, State::Dropped);
    }

    #[test]
    fn partial_write_or_unknown_method_preserves_both_lines_on_reconnect() {
        for (result, state) in [
            (Ok(DraftDelivery::Uncertain), State::Uncertain),
            (Err(RpcError::new(codes::UNKNOWN_METHOD, "unknown method")), State::Unsupported),
        ] {
            let mut u = Unsent::default();
            let k = key();
            let run = Some(RunIdentity { instance: Uuid::new_v4(), seq: 9 });
            u.observe(k, run);
            u.capture(k, &[Typed::Text("첫 줄".into()), Typed::Enter, Typed::Text("둘째 줄".into())]);
            assert_eq!(u.get(&k).unwrap().state, State::Editing(None));
            // A changed observation never retargets the existing draft.
            u.observe(k, Some(RunIdentity { instance: Uuid::new_v4(), seq: 1 }));
            let req = u.begin(&k, run).unwrap();
            u.finish(&k, req.attempt, result);
            u.observe(k, run);
            u.finish(&k, req.attempt, Ok(DraftDelivery::Written));
            let held = u.get(&k).unwrap();
            assert_eq!(held.text, "첫 줄\n둘째 줄");
            assert_eq!(held.state, state);
            assert!(u.begin(&k, run).is_none());
        }
    }

    #[test]
    fn pasted_breaks_require_fresh_confirmation_but_explicit_enter_survives() {
        let mut u = Unsent::default();
        let k = key();
        let run = Some(RunIdentity { instance: Uuid::new_v4(), seq: 1 });
        u.observe(k, run);
        let mut keys = typed(vec![egui::Event::Text("앞".into()), egui::Event::Paste("첫\r\n둘째".into())], false);
        keys.extend([Typed::Backspace, Typed::Text("끝".into()), Typed::Enter]);
        u.capture(k, &keys);
        let first = u.begin(&k, run).unwrap();
        assert_eq!(first.text.encode(false), Err(DraftDelivery::ConfirmPaste));
        assert_eq!(first.text.encode(true).unwrap(), "앞\x1b[200~첫\r\n둘\x1b[201~끝\r".as_bytes());
        u.finish(&k, first.attempt, Ok(DraftDelivery::ConfirmPaste));
        assert!(u.begin(&k, None).is_none());
        let approved = u.begin(&k, run).unwrap();
        assert_ne!(first.attempt, approved.attempt);
        assert_eq!(approved.text.encode(false).unwrap(), "앞첫\r둘끝\r".as_bytes());
    }

    #[test]
    fn an_offline_enter_commits_the_last_korean_syllable_before_submitting() {
        use egui::{Event, ImeEvent, Key as EguiKey, Modifiers};
        let key_event =
            |key| Event::Key { key, pressed: true, physical_key: None, repeat: false, modifiers: Modifiers::NONE };
        let preedit = Event::Ime(ImeEvent::Preedit { text: "끝".into(), active_range_chars: None });
        let commit = Event::Ime(ImeEvent::Commit("끝".into()));
        for (events, composing) in [
            (vec![preedit.clone(), key_event(EguiKey::Enter), commit.clone()], false),
            (vec![key_event(EguiKey::Enter), commit], true),
        ] {
            let k = key();
            let mut u = Unsent::default();
            let run = Some(RunIdentity { instance: Uuid::new_v4(), seq: 1 });
            u.observe(k, run);
            u.capture(k, &[Typed::Text("작업".into())]);
            u.capture(k, &typed(events, composing));
            assert_eq!(u.begin(&k, run).unwrap().text.encode(false).unwrap(), "작업끝\r".as_bytes());
        }
        assert!(typed(vec![preedit, key_event(EguiKey::Backspace)], false).is_empty());
        assert!(typed(vec![key_event(EguiKey::Enter)], true).is_empty());
    }

    #[test]
    fn long_preview_is_cut() {
        let p = preview(&"가".repeat(200));
        assert!(p.contains(" … ") && p.chars().count() < 90);
    }
}
