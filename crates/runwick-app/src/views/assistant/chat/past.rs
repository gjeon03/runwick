//! What was said before the host's items begin, read from the records page by page: the newest
//! page with the conversation, each older one when the person scrolls up to it.

use crate::App;
use crate::client::HostKey;
use runwick_core::Ts;
use runwick_core::api::records::{
    ConversationCursor, ConversationMessage, ConversationPage, ConversationQuery, MessageId, RecordsConversationPage,
};
use runwick_core::api::sessions::SessionId;
use std::sync::Arc;

#[derive(Default)]
pub struct Past {
    /// The page all others follow: where the items begin, and its first message.
    of: Option<(Option<Ts>, Option<MessageId>)>,
    newest: Option<Arc<ConversationPage>>,
    /// Pages before it, the newest first.
    older: Vec<Arc<ConversationPage>>,
    reading: bool,
    pub failed: Option<String>,
}

impl Past {
    /// Read the newest page when it is not known or the records changed.
    pub fn update(&mut self, app: &mut App, session_id: SessionId, until: Option<Ts>) {
        let q = app.hub.reading_page::<RecordsConversationPage>(
            HostKey::Local,
            &ConversationQuery { session_id, before: None, until },
        );
        if let Some(page) = q.data {
            let of = Some((until, page.messages.first().map(|m| m.id)));
            if self.of != of {
                (self.of, self.reading) = (of, false);
                self.older.clear();
            }
            self.newest = Some(page);
        }
        if self.older.is_empty() {
            self.failed = q.error.map(|e| e.message);
        }
    }

    /// Nothing is known yet, not even that there is nothing.
    pub fn unknown(&self) -> bool {
        self.newest.is_none() && self.failed.is_none()
    }

    pub fn messages(&self) -> impl Iterator<Item = &ConversationMessage> {
        self.older.iter().rev().chain(&self.newest).flat_map(|page| &page.messages)
    }

    fn oldest(&self) -> Option<&ConversationPage> {
        self.older.last().or(self.newest.as_ref()).map(|p| &**p)
    }

    pub fn has_older(&self) -> bool {
        self.oldest().is_some_and(|p| p.has_older)
    }

    pub fn reading(&self) -> bool {
        self.reading
    }

    /// The query for the page before the oldest one, unless it is on its way.
    fn next(&mut self, session_id: SessionId) -> Option<ConversationQuery> {
        let first = self.oldest().filter(|p| p.has_older && !self.reading)?.messages.first()?;
        let before = Some(ConversationCursor { seq: first.seq, id: first.id });
        self.reading = true;
        Some(ConversationQuery { session_id, before, until: None })
    }

    pub fn read_older(&mut self, app: &mut App, session_id: SessionId) {
        let Some(q) = self.next(session_id) else { return };
        let (of, before) = (self.of, q.before);
        app.hub.call::<RecordsConversationPage>(HostKey::Local, q, move |app, res| {
            let Some(chat) = app.feat.assistant.chat.chats.get_mut(&session_id) else { return };
            let past = &mut chat.past;
            let first = past.oldest().and_then(|p| p.messages.first()).map(|m| (m.seq, m.id));
            if past.of != of || first != before.map(|c| (c.seq, c.id)) {
                return;
            }
            past.reading = false;
            match res {
                Ok(page) => {
                    past.failed = None;
                    past.older.push(Arc::new(page));
                }
                Err(e) => past.failed = Some(e.message),
            }
        });
    }

    #[cfg(test)]
    pub fn push_older(&mut self, page: ConversationPage) {
        self.older.push(Arc::new(page));
    }
}
