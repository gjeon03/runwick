//! Each window owns a locked recovery journal; another window only takes abandoned journals.
use super::{Draft, has_unsaved};
use crate::App;
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// How often the drafts are put together for the journal while the person types.
const EVERY: Duration = Duration::from_millis(500);

#[derive(Default)]
pub(super) struct State {
    lock: Option<File>,
    journal: Journal,
    read_error: Option<String>,
    pub extra: BTreeMap<Uuid, Draft>,
}

/// The journal file of this window. A write waits for the disk (about 10 ms, longer on a busy
/// one), so while the person types another thread does it.
#[derive(Default)]
struct Journal {
    path: Option<PathBuf>,
    /// The text last written, or being written.
    last: Option<String>,
    looked: Option<Instant>,
    writing: Option<Receiver<std::io::Result<()>>>,
    error: Option<String>,
    /// Journals of closed windows, removed once their drafts are in this one.
    reclaimed: Vec<(PathBuf, File)>,
}

impl Journal {
    /// Write what `json` gives if it changed, without waiting for it, at most once in [`EVERY`].
    /// Returns whether to call again soon: something may still have to be written.
    fn write_soon(&mut self, now: Instant, json: impl FnOnce() -> Option<String>) -> bool {
        let Some(path) = self.path.clone() else { return false };
        match self.writing.as_ref().map(Receiver::try_recv) {
            Some(Err(TryRecvError::Empty)) => return true,
            Some(Ok(result)) => self.finished(result),
            Some(Err(TryRecvError::Disconnected)) => self.finished(Err(writer_gone())),
            None => {}
        }
        if self.looked.is_some_and(|at| now.saturating_duration_since(at) < EVERY) {
            return self.error.is_none();
        }
        self.looked = Some(now);
        let Some(json) = json().filter(|json| self.last.as_ref() != Some(json)) else { return false };
        self.last = Some(json.clone());
        let (done, writing) = channel();
        self.writing = Some(writing);
        std::thread::spawn(move || {
            let _ = done.send(write_atomic(&path, &json));
        });
        true
    }

    /// Write `json` and wait until it is on the disk.
    fn write_now(&mut self, json: String) {
        let Some(path) = self.path.clone() else { return };
        // Both writes use the same temporary file, and this one has to be the last.
        if let Some(writing) = self.writing.take() {
            self.finished(writing.recv().unwrap_or_else(|_| Err(writer_gone())));
        }
        if self.last.as_ref() != Some(&json) {
            let result = write_atomic(&path, &json);
            self.last = Some(json);
            self.finished(result);
        }
    }

    fn finished(&mut self, result: std::io::Result<()>) {
        self.writing = None;
        match result {
            Ok(()) => {
                self.error = None;
                for (old, lock) in self.reclaimed.drain(..) {
                    let _ = std::fs::remove_file(&old);
                    let _ = std::fs::remove_file(old.with_extension("lock"));
                    drop(lock);
                }
            }
            Err(e) => {
                self.last = None;
                self.error = Some(format!("노트 복구본을 보관하지 못했어요: {e}"));
            }
        }
    }
}

fn writer_gone() -> std::io::Error {
    std::io::Error::other("저장이 중간에 멈췄어요")
}

fn lock_for(path: &Path) -> std::io::Result<Option<File>> {
    let file =
        OpenOptions::new().create(true).truncate(false).write(true).mode(0o600).open(path.with_extension("lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

pub(super) fn restore(app: &mut App) {
    let dir = runwick_core::paths::home().join("notes-drafts");
    let result = std::fs::create_dir_all(&dir).and_then(|()| std::fs::read_dir(&dir));
    let files = match result {
        Ok(files) => files,
        Err(e) => {
            app.feat.notes.recovery.journal.error = Some(format!("노트 복구 폴더를 열지 못했어요: {e}"));
            return;
        }
    };
    let path = dir.join(format!("{}.json", Uuid::new_v4()));
    match lock_for(&path) {
        Ok(Some(lock)) => {
            app.feat.notes.recovery.journal.path = Some(path.clone());
            app.feat.notes.recovery.lock = Some(lock);
        }
        _ => {
            app.feat.notes.recovery.journal.error = Some("노트 복구본을 잠글 수 없어요".into());
            return;
        }
    }
    for entry in files.flatten() {
        let old = entry.path();
        if old == path || old.extension().is_none_or(|e| e != "json") {
            continue;
        }
        let Ok(Some(lock)) = lock_for(&old) else { continue };
        let read = std::fs::read_to_string(&old)
            .map_err(|e| e.to_string())
            .and_then(|s| serde_json::from_str::<Vec<Draft>>(&s).map_err(|e| e.to_string()));
        match read {
            Ok(drafts) => {
                for mut d in drafts {
                    d.flush = true;
                    let id = d.base.id;
                    if let Some(first) = app.feat.notes.entries.get(&id) {
                        if first.title != d.title || first.body != d.body || first.position != d.position {
                            app.feat.notes.recovery.extra.insert(Uuid::new_v4(), d);
                        }
                    } else {
                        app.feat.notes.entries.insert(id, d);
                    }
                }
                app.feat.notes.recovery.journal.reclaimed.push((old, lock));
            }
            Err(e) => {
                app.feat.notes.recovery.read_error = Some(format!("읽지 못한 노트 복구본을 그대로 보관했어요: {e}"))
            }
        }
    }
    if has_unsaved(app) {
        app.toast_info("저장하지 못했던 노트 초안을 복구했어요");
    }
    persist(app);
}

/// Keep the unsaved drafts on the disk before going on (the window is closing).
pub(super) fn persist(app: &mut App) {
    let notes = &mut app.feat.notes;
    if let Some(json) = drafts(&notes.entries, &notes.recovery.extra) {
        notes.recovery.journal.write_now(json);
    }
}

/// Keep the unsaved drafts on the disk without holding up the window. Returns whether to call
/// again soon.
pub(super) fn persist_soon(app: &mut App) -> bool {
    let notes = &mut app.feat.notes;
    let State { journal, extra, .. } = &mut notes.recovery;
    // The usual case, every frame: nothing is unsaved and the journal says so.
    let nothing = extra.is_empty() && !notes.entries.values().any(Draft::unsaved);
    if nothing && journal.writing.is_none() && journal.last.as_deref() == Some("[]") {
        return false;
    }
    journal.write_soon(Instant::now(), || drafts(&notes.entries, extra))
}

fn drafts(entries: &BTreeMap<Uuid, Draft>, extra: &BTreeMap<Uuid, Draft>) -> Option<String> {
    let drafts: Vec<_> = entries.values().filter(|d| d.unsaved()).chain(extra.values()).collect();
    serde_json::to_string(&drafts).ok()
}

fn write_atomic(path: &Path, json: &str) -> std::io::Result<()> {
    let next = path.with_extension("next");
    let mut file = OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&next)?;
    file.write_all(json.as_bytes())?;
    file.sync_all()?;
    std::fs::rename(next, path)?;
    if let Some(parent) = path.parent() {
        File::open(parent)?.sync_all()?;
    }
    Ok(())
}

pub(super) fn show(app: &mut App, ctx: &egui::Context) {
    let errors: Vec<_> = app
        .feat
        .notes
        .entries
        .iter()
        .filter(|(_, d)| d.error.is_some() || d.conflict.is_some())
        .map(|(id, d)| (*id, d.title.clone()))
        .collect();
    let extras: Vec<_> = app.feat.notes.recovery.extra.iter().map(|(id, d)| (*id, d.clone())).collect();
    if !app.feat.notes.close_pending
        && errors.is_empty()
        && extras.is_empty()
        && app.feat.notes.recovery.journal.error.is_none()
        && app.feat.notes.recovery.read_error.is_none()
    {
        return;
    }
    egui::Window::new("노트 저장 확인").id(egui::Id::unique("notes-recovery")).resizable(false).show(ctx, |ui| {
        if let Some(error) = &app.feat.notes.recovery.journal.error {
            ui.label(error);
        }
        if let Some(error) = &app.feat.notes.recovery.read_error {
            ui.label(error);
        }
        if app.feat.notes.close_pending {
            ui.label("노트를 저장한 뒤 창을 닫아요. 저장되지 않은 내용은 초안으로 보관해요.");
            if ui.button("창 열어 두기").clicked() {
                app.feat.notes.close_pending = false;
            }
            if app.feat.notes.recovery.journal.path.is_some()
                && app.feat.notes.recovery.journal.error.is_none()
                && ui.button("초안을 보관하고 창 닫기").clicked()
            {
                persist(app);
                if app.feat.notes.recovery.journal.error.is_none() {
                    app.feat.notes.close_pending = false;
                    app.feat.notes.allow_close = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
        for (id, title) in &errors {
            ui.push_id(id, |ui| {
                ui.horizontal(|ui| {
                    ui.label(title);
                    if ui.button("열기").clicked() {
                        if app.feat.notes.entries[id].base.project_id.is_none() {
                            app.ui.show_panel_root(crate::state::RightPanel::Memo, None);
                        } else {
                            super::open(app, *id);
                        }
                        app.feat.notes.close_pending = false;
                    }
                    if ui.button("복사").clicked() {
                        ctx.copy_text(app.feat.notes.entries[id].whole_text());
                    }
                    if ui.button("다시 시도").clicked() {
                        let d = app.feat.notes.entries.get_mut(id).unwrap();
                        d.error = None;
                        d.flush = true;
                    }
                });
                if app.feat.notes.entries[id].deleted && ui.button("초안으로 새 노트 만들기").clicked() {
                    let d = app.feat.notes.entries[id].clone();
                    super::list::recover(app, d, None);
                }
            });
        }
        for (key, draft) in extras {
            ui.push_id(key, |ui| {
                ui.label(format!("다른 창의 초안: {}", draft.title));
                if ui.button("복사").clicked() {
                    ctx.copy_text(draft.whole_text());
                }
                let global = draft.base.project_id.is_none();
                let label = if global { "현재 프로젝트의 새 노트로 보관" } else { "새 노트로 보관" };
                if ui
                    .add_enabled(!global || app.ui.selected_project.is_some(), egui::Button::new(label))
                    .on_disabled_hover_text("보관할 프로젝트를 먼저 골라 주세요")
                    .clicked()
                {
                    super::list::recover(app, draft, Some(key));
                }
            });
        }
        if errors.is_empty() && has_unsaved(app) {
            ui.label("저장 중…");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn active_window_journals_are_locked_and_independent() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-tmp")
            .join(format!("note-journal-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.json");
        let b = dir.join("b.json");
        let lock = lock_for(&a).unwrap().unwrap();
        assert!(lock_for(&a).unwrap().is_none());
        write_atomic(&a, "[1]").unwrap();
        write_atomic(&b, "[]").unwrap();
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "[1]");
        drop(lock);
        assert!(lock_for(&a).unwrap().is_some());
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn journal() -> (Journal, PathBuf, PathBuf) {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-tmp")
            .join(format!("note-journal-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.json");
        (Journal { path: Some(path.clone()), ..Default::default() }, path, dir)
    }

    fn read(path: &Path) -> Option<String> {
        std::fs::read_to_string(path).ok()
    }

    /// Look every 100 ms, as the window does, until nothing is left to write. Returns the time of
    /// the last look.
    fn settle(journal: &mut Journal, json: &str, mut now: Instant) -> Instant {
        let deadline = Instant::now() + Duration::from_secs(20);
        while journal.write_soon(now, || Some(json.to_string())) {
            assert!(Instant::now() < deadline, "still not settled");
            std::thread::sleep(Duration::from_millis(5));
            now += Duration::from_millis(100);
        }
        now
    }

    #[test]
    fn typing_is_gathered_and_the_last_text_is_written() {
        let (mut journal, path, dir) = journal();
        let looked = settle(&mut journal, "a", Instant::now());
        assert_eq!(read(&path).as_deref(), Some("a"));
        // Every key within the interval: not even put together, and another look is asked for.
        for ms in [1, 100, EVERY.as_millis() as u64 - 1] {
            assert!(journal.write_soon(looked + Duration::from_millis(ms), || panic!("within the interval")));
        }
        assert_eq!(read(&path).as_deref(), Some("a"));
        let looked = settle(&mut journal, "abc", looked + EVERY);
        assert_eq!(read(&path).as_deref(), Some("abc"));
        // Nothing new: nothing to write and no more looks.
        assert!(!journal.write_soon(looked + EVERY, || Some("abc".into())));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn closing_writes_the_last_text_before_it_returns() {
        let (mut journal, path, dir) = journal();
        let start = Instant::now();
        for i in 0..20 {
            assert!(journal.write_soon(start + EVERY * i, || Some(format!("typing {i}"))));
            journal.write_now(format!("closing {i}"));
            assert_eq!(read(&path), Some(format!("closing {i}")));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_failed_write_is_reported_tried_again_and_keeps_the_older_journal() {
        let (mut journal, path, dir) = journal();
        let old = dir.join("old.json");
        std::fs::write(&old, "[]").unwrap();
        journal.reclaimed.push((old.clone(), lock_for(&old).unwrap().unwrap()));
        let blocked = path.with_extension("next");
        std::fs::create_dir(&blocked).unwrap();
        let looked = settle(&mut journal, "draft", Instant::now());
        assert!(journal.error.is_some() && old.exists() && read(&path).is_none());
        std::fs::remove_dir(&blocked).unwrap();
        settle(&mut journal, "draft", looked + EVERY);
        assert!(journal.error.is_none() && !old.exists());
        assert_eq!(read(&path).as_deref(), Some("draft"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Typing in a note leaves the window free; the draft is on the disk soon after, and the
    /// journal is empty again once nothing is unsaved.
    #[test]
    fn the_window_keeps_a_typed_draft_without_waiting() {
        let ctx = egui::Context::default();
        let mut app = App::offline(&ctx);
        let (journal, path, dir) = journal();
        app.feat.notes.recovery.journal = journal;
        persist(&mut app);
        assert_eq!(read(&path).as_deref(), Some("[]"));
        assert!(!persist_soon(&mut app), "nothing to do while nothing is unsaved");

        let mut draft = Draft::new(super::super::model::tests::note());
        draft.body = "typed".into();
        let id = draft.base.id;
        app.feat.notes.entries.insert(id, draft);
        let until = |app: &mut App, wanted: &dyn Fn(&str) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(20);
            while persist_soon(app) || !read(&path).is_some_and(|text| wanted(&text)) {
                assert!(Instant::now() < deadline, "{:?}", read(&path));
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        until(&mut app, &|text| text.contains("typed"));
        app.feat.notes.entries.remove(&id);
        until(&mut app, &|text| text == "[]");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
