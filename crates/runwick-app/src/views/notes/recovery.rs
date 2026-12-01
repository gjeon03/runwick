//! Each window owns a locked recovery journal; another window only takes abandoned journals.
use super::{Draft, has_unsaved};
use crate::App;
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Default)]
pub(super) struct State {
    path: Option<PathBuf>,
    lock: Option<File>,
    last: Option<String>,
    pub error: Option<String>,
    read_error: Option<String>,
    reclaimed: Vec<(PathBuf, File)>,
    pub extra: BTreeMap<Uuid, Draft>,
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
            app.feat.notes.recovery.error = Some(format!("노트 복구 폴더를 열지 못했어요: {e}"));
            return;
        }
    };
    let path = dir.join(format!("{}.json", Uuid::new_v4()));
    match lock_for(&path) {
        Ok(Some(lock)) => {
            app.feat.notes.recovery.path = Some(path.clone());
            app.feat.notes.recovery.lock = Some(lock);
        }
        _ => {
            app.feat.notes.recovery.error = Some("노트 복구본을 잠글 수 없어요".into());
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
                app.feat.notes.recovery.reclaimed.push((old, lock));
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

pub(super) fn persist(app: &mut App) {
    let state = &mut app.feat.notes;
    let Some(path) = &state.recovery.path else { return };
    let drafts: Vec<_> = state
        .entries
        .values()
        .filter(|d| d.dirty() || d.saving.is_some())
        .chain(state.recovery.extra.values())
        .collect();
    let Ok(json) = serde_json::to_string(&drafts) else { return };
    if state.recovery.last.as_ref() == Some(&json) {
        return;
    }
    match write_atomic(path, &json) {
        Ok(()) => {
            state.recovery.last = Some(json);
            state.recovery.error = None;
            for (old, lock) in state.recovery.reclaimed.drain(..) {
                let _ = std::fs::remove_file(&old);
                let _ = std::fs::remove_file(old.with_extension("lock"));
                drop(lock);
            }
        }
        Err(e) => state.recovery.error = Some(format!("노트 복구본을 보관하지 못했어요: {e}")),
    }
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
        && app.feat.notes.recovery.error.is_none()
        && app.feat.notes.recovery.read_error.is_none()
    {
        return;
    }
    egui::Window::new("노트 저장 확인").id(egui::Id::unique("notes-recovery")).resizable(false).show(ctx, |ui| {
        if let Some(error) = &app.feat.notes.recovery.error {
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
            if app.feat.notes.recovery.path.is_some()
                && app.feat.notes.recovery.error.is_none()
                && ui.button("초안을 보관하고 창 닫기").clicked()
            {
                persist(app);
                if app.feat.notes.recovery.error.is_none() {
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
}
