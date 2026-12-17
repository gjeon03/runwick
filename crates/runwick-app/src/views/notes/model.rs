use runwick_core::api::notes::{Note, UpdateNote};
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

pub const DEBOUNCE: Duration = Duration::from_millis(800);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flush {
    TabClose,
    WorkspaceChange,
    PanelChange,
    WindowClose,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Draft {
    pub base: Note,
    pub title: String,
    pub body: String,
    pub position: i64,
    #[serde(default)]
    pub unconfirmed: bool,
    #[serde(skip)]
    pub edited: Option<Instant>,
    #[serde(skip)]
    pub saving: Option<(String, String, i64)>,
    #[serde(skip)]
    pub conflict: Option<Note>,
    #[serde(skip)]
    pub error: Option<String>,
    #[serde(skip)]
    pub notice: Option<String>,
    #[serde(skip)]
    pub flush: bool,
    #[serde(skip)]
    pub preview: bool,
    #[serde(skip)]
    pub selection: Option<std::ops::Range<usize>>,
    #[serde(skip)]
    pub focus_title: bool,
    #[serde(skip)]
    pub deleted: bool,
}

impl Draft {
    pub fn new(note: Note) -> Self {
        Self {
            title: note.title.clone(),
            body: note.body.clone(),
            position: note.position,
            base: note,
            unconfirmed: false,
            edited: None,
            saving: None,
            conflict: None,
            error: None,
            notice: None,
            flush: false,
            preview: false,
            selection: None,
            focus_title: false,
            deleted: false,
        }
    }

    pub fn dirty(&self) -> bool {
        self.unconfirmed
            || self.title != self.base.title
            || self.body != self.base.body
            || self.position != self.base.position
    }

    /// Something in it is not confirmed to be stored yet.
    pub fn unsaved(&self) -> bool {
        self.dirty() || self.saving.is_some()
    }

    pub fn edit(&mut self, now: Instant) {
        self.edited = Some(now);
        self.error = None;
    }

    pub fn request_flush(&mut self, _reason: Flush) {
        if self.unsaved() {
            self.flush = true;
        }
    }

    pub fn due(&self, now: Instant) -> bool {
        self.dirty()
            && !self.deleted
            && self.saving.is_none()
            && self.conflict.is_none()
            && self.error.is_none()
            && (self.flush || self.edited.is_some_and(|at| now.saturating_duration_since(at) >= DEBOUNCE))
    }

    pub fn start_save(&mut self) -> UpdateNote {
        self.flush = false;
        self.unconfirmed = true;
        self.saving = Some((self.title.clone(), self.body.clone(), self.position));
        UpdateNote {
            id: self.base.id,
            updated_at: self.base.updated_at,
            title: Some(self.title.clone()),
            body: Some(self.body.clone()),
            position: Some(self.position),
        }
    }

    pub fn saved(&mut self, note: Note) {
        if let Some((title, body, position)) = self.saving.take() {
            if self.title == title {
                self.title = note.title.clone();
            }
            if self.body == body {
                self.body = note.body.clone();
            }
            if self.position == position {
                self.position = note.position;
            }
        }
        self.base = note;
        self.unconfirmed = false;
        if !self.dirty() {
            self.flush = false;
        }
        self.error = None;
        self.conflict = None;
    }

    pub fn observe(&mut self, current: Note) {
        self.deleted = false;
        if self.saving.is_some() || current.updated_at == self.base.updated_at {
            return;
        }
        self.authoritative(current);
    }

    pub fn authoritative(&mut self, current: Note) {
        self.deleted = false;
        if self.dirty()
            && (self.title != current.title || self.body != current.body || self.position != current.position)
        {
            self.conflict = Some(current);
        } else {
            self.replace(current);
        }
    }

    fn replace(&mut self, current: Note) {
        self.title = current.title.clone();
        self.body = current.body.clone();
        self.position = current.position;
        self.base = current;
        self.unconfirmed = false;
        self.flush = false;
        self.conflict = None;
        self.error = None;
        self.selection = None;
    }

    pub fn keep_mine(&mut self) {
        if let Some(current) = self.conflict.take() {
            self.base = current;
            self.flush = true;
            self.error = None;
        }
    }

    pub fn load_current(&mut self) -> Option<String> {
        let current = self.conflict.take()?;
        let mine = self.whole_text();
        self.replace(current);
        Some(mine)
    }

    pub fn whole_text(&self) -> String {
        format!("# {}\n\n{}", self.title, self.body)
    }

    pub fn send_text(&self) -> String {
        selected_or_whole(&self.body, self.selection.clone())
    }
}

pub fn selected_or_whole(body: &str, selection: Option<std::ops::Range<usize>>) -> String {
    if let Some(range) = selection.filter(|r| r.start < r.end) {
        let text: String = body.chars().skip(range.start).take(range.end - range.start).collect();
        if !text.is_empty() {
            return text;
        }
    }
    body.to_owned()
}

pub fn ordered(notes: &[Note]) -> Vec<&Note> {
    let mut notes: Vec<_> = notes.iter().collect();
    notes.sort_by_key(|n| (n.position, n.created_at, n.id));
    notes
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub fn note() -> Note {
        let now = runwick_core::now();
        Note {
            id: uuid::Uuid::new_v4(),
            project_id: Some(uuid::Uuid::new_v4()),
            title: "메모".into(),
            body: "원문".into(),
            position: 0,
            created_at: now,
            updated_at: now,
        }
    }

    #[test]
    fn autosave_waits_for_last_edit_and_flushes_every_lifecycle_boundary() {
        let start = Instant::now();
        let mut d = Draft::new(note());
        d.body.push('a');
        d.edit(start);
        assert!(!d.due(start + Duration::from_millis(799)));
        d.edit(start + Duration::from_millis(700));
        assert!(!d.due(start + Duration::from_millis(800)));
        assert!(d.due(start + Duration::from_millis(1500)));
        for reason in [Flush::TabClose, Flush::WorkspaceChange, Flush::PanelChange, Flush::WindowClose] {
            let mut d = d.clone();
            d.edit(start);
            d.request_flush(reason);
            assert!(d.due(start));
            d.start_save();
            assert!(!d.due(start + DEBOUNCE));
        }
    }

    #[test]
    fn clean_transitions_do_not_skip_the_next_debounce() {
        let mut d = Draft::new(note());
        d.request_flush(Flush::PanelChange);
        let now = Instant::now();
        d.body.push('x');
        d.edit(now);
        assert!(!d.due(now));
        assert!(d.due(now + DEBOUNCE));
    }

    #[test]
    fn recovery_preserves_reverting_an_unacknowledged_save() {
        let mut d = Draft::new(note());
        let original = d.body.clone();
        d.body = "sending".into();
        d.start_save();
        d.body = original.clone();
        let mut recovered: Draft = serde_json::from_str(&serde_json::to_string(&d).unwrap()).unwrap();
        assert!(recovered.dirty());
        let mut remote = d.base.clone();
        remote.body = "sending".into();
        remote.updated_at += chrono::Duration::milliseconds(1);
        recovered.authoritative(remote);
        assert!(recovered.conflict.is_some());
        assert_eq!(recovered.body, original);
    }

    #[test]
    fn restored_older_host_revision_is_authoritative_and_stops_retrying() {
        let mut d = Draft::new(note());
        let mut backup = d.base.clone();
        backup.updated_at -= chrono::Duration::days(1);
        backup.body = "backup".into();
        d.observe(backup.clone());
        assert_eq!(d.body, "backup");
        d.body = "local".into();
        backup.updated_at -= chrono::Duration::days(1);
        d.authoritative(backup);
        assert!(d.conflict.is_some());
        assert!(!d.due(Instant::now()));
    }

    #[test]
    fn acknowledgement_keeps_edits_made_during_save() {
        let mut d = Draft::new(note());
        d.body = "첫 저장".into();
        d.start_save();
        let mut saved = d.base.clone();
        saved.body = d.body.clone();
        d.body = "저장 중 추가 입력".into();
        d.saved(saved);
        assert!(d.dirty());
        assert_eq!(d.body, "저장 중 추가 입력");
    }

    #[test]
    fn conflict_preserves_mine_and_loading_returns_clipboard_copy() {
        let mut d = Draft::new(note());
        let mut newer = d.base.clone();
        newer.body = "다른 창".into();
        newer.updated_at += chrono::Duration::milliseconds(1);
        d.observe(newer.clone());
        assert_eq!(d.body, "다른 창");
        assert!(d.conflict.is_none());
        d.body = "내 초안".into();
        newer.body = "더 최신".into();
        newer.updated_at += chrono::Duration::milliseconds(1);
        d.observe(newer.clone());
        assert_eq!(d.body, "내 초안");
        let mut keep = d.clone();
        keep.keep_mine();
        assert!(keep.due(Instant::now()));
        assert_eq!(keep.base.updated_at, newer.updated_at);
        assert!(d.load_current().unwrap().contains("내 초안"));
        assert_eq!(d.body, "더 최신");
        assert!(!d.dirty());
    }

    #[test]
    fn selection_is_character_based_and_empty_means_whole_body() {
        assert_eq!(selected_or_whole("가🙂bc", Some(1..3)), "🙂b");
        assert_eq!(selected_or_whole("전체", Some(1..1)), "전체");
        assert_eq!(selected_or_whole("전체", None), "전체");
    }

    #[test]
    fn a_restored_deleted_note_can_save_again_after_conflict_choice() {
        let mut d = Draft::new(note());
        d.body = "my draft".into();
        d.deleted = true;
        let mut restored = d.base.clone();
        restored.body = "restored".into();
        restored.updated_at += chrono::Duration::seconds(1);
        d.observe(restored);
        assert!(!d.deleted);
        assert!(d.conflict.is_some());
        d.keep_mine();
        assert!(d.due(Instant::now()));
    }

    #[test]
    fn sidebar_order_uses_position_before_edit_time() {
        let a = note();
        let mut b = note();
        b.position = -1;
        assert_eq!(ordered(&[a.clone(), b.clone()]).iter().map(|n| n.id).collect::<Vec<_>>(), vec![b.id, a.id]);
    }
}
