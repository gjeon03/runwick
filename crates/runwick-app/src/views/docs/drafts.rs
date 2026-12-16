//! Unsaved buffers survive closing the app: they are kept in this computer's host (kv
//! `docs.drafts`, also for documents of remote devices) shortly after each edit and on exit, and
//! restored on the next start. A restored draft is checked against the disk before saving.

use super::Entry;
use super::model::{Doc, Draft};
use crate::App;
use crate::client::HostKey;
use crate::shell::layout;
use runwick_core::api::host::{KvGet, KvKey, KvPut, KvSet};
use runwick_core::rpc::{RpcError, codes};
use std::time::{Duration, Instant};

const KEY: &str = "docs.drafts";
const DEBOUNCE: Duration = Duration::from_millis(1500);
/// Larger buffers are not kept as drafts (editing is limited well below this).
const MAX_DRAFT_BYTES: usize = 2 * 1024 * 1024;

#[derive(Default)]
pub struct State {
    requested: bool,
    /// Drafts were read (or there were none); only then may they be written.
    restored: bool,
    changed_at: Option<Instant>,
    last_written: Option<Vec<Draft>>,
    pending_writes: usize,
}

/// Something about unsaved buffers changed; write the drafts soon.
pub fn touch(app: &mut App) {
    app.feat.docs.drafts.changed_at = Some(Instant::now());
}

/// Read the drafts once this computer's host is connected.
pub fn restore(app: &mut App) {
    let st = &mut app.feat.docs.drafts;
    if st.requested || !app.hub.state(HostKey::Local).is_connected() {
        return;
    }
    st.requested = true;
    app.hub.call::<KvGet>(HostKey::Local, KvKey { key: KEY.into() }, |app, res| {
        let drafts = match res {
            Ok(Some(v)) => serde_json::from_value::<Vec<Draft>>(v).unwrap_or_else(|e| {
                tracing::warn!("drafts ignored: {e}");
                Vec::new()
            }),
            Ok(None) => Vec::new(),
            Err(e) => {
                // Keep trying later; never overwrite drafts we could not read.
                tracing::warn!("drafts not restored: {}", e.message);
                app.feat.docs.drafts.requested = false;
                layout::continue_shutdown_save(app, Err(e));
                return;
            }
        };
        app.feat.docs.drafts.restored = true;
        let mut drafts = drafts;
        drafts.sort_by(|a, b| (a.ws, &a.path).cmp(&(b.ws, &b.path)));
        for d in &drafts {
            let key = (d.ws, d.path.clone());
            match app.feat.docs.entries.get_mut(&key) {
                // Typed into before the drafts arrived: keep that buffer, it is newer.
                Some(e) if e.doc.dirty() => {}
                // Opened (maybe still loading) before the drafts arrived: the draft replaces the
                // untouched buffer and is checked against the disk like any restored draft.
                Some(e) => {
                    e.doc = Doc::from_draft(d);
                    e.ui.reading = false;
                    e.ui.polling = false;
                }
                None => {
                    app.feat.docs.entries.insert(key, Entry::new(Doc::from_draft(d)));
                }
            }
        }
        if !drafts.is_empty() {
            tracing::info!("restored {} unsaved document(s)", drafts.len());
        }
        app.feat.docs.drafts.last_written = Some(drafts);
        layout::continue_shutdown_save(app, Ok(()));
    });
}

fn collect(app: &App, include_large: bool) -> Vec<Draft> {
    let mut drafts: Vec<Draft> = app
        .feat
        .docs
        .entries
        .values()
        .filter_map(|e| e.doc.draft())
        .filter(|d| include_large || d.text.len() <= MAX_DRAFT_BYTES)
        .collect();
    drafts.sort_by(|a, b| (a.ws, &a.path).cmp(&(b.ws, &b.path)));
    drafts
}

/// Dirty buffers can change again while the host is committing an earlier snapshot.
fn write(app: &mut App, include_large: bool) -> Result<bool, RpcError> {
    if !app.hub.state(HostKey::Local).is_connected() {
        return Err(RpcError::new(codes::DISCONNECTED, "실행 관리자에 연결되지 않아 문서 초안을 저장하지 못했어요"));
    }
    if !app.feat.docs.drafts.restored {
        return Ok(false);
    }
    let mut drafts = collect(app, include_large);
    let st = &mut app.feat.docs.drafts;
    st.changed_at = None;
    if let Some(previous) = &st.last_written {
        // The timestamp describes the save itself. Compare every other persisted field.
        for (draft, saved) in drafts.iter_mut().zip(previous) {
            draft.saved_at = saved.saved_at;
        }
        if previous == &drafts {
            return Ok(st.pending_writes == 0);
        }
    }
    let now = runwick_core::now();
    for draft in &mut drafts {
        draft.saved_at = now;
    }
    let value = serde_json::to_value(&drafts).map_err(RpcError::internal)?;
    st.last_written = Some(drafts);
    st.pending_writes += 1;
    app.hub.call::<KvPut>(HostKey::Local, KvSet { key: KEY.into(), value }, |app, res| {
        let st = &mut app.feat.docs.drafts;
        st.pending_writes -= 1;
        // The host serves requests concurrently. Confirm the latest snapshot again after
        // overlapping saves rather than relying on their commit order.
        if res.is_err() || st.pending_writes > 0 {
            st.last_written = None;
            touch(app);
        }
        if let Err(e) = &res {
            tracing::warn!("drafts not saved: {}", e.message);
        }
        layout::continue_shutdown_save(app, res);
    });
    Ok(false)
}

/// Called again after each host reply until the latest draft set is durable.
pub(super) fn ready_for_shutdown(app: &mut App) -> Result<bool, RpcError> {
    if !app.feat.docs.drafts.restored {
        restore(app);
        return Ok(false);
    }
    if app.feat.docs.drafts.pending_writes != 0 {
        return Ok(false);
    }
    write(app, true)
}

/// Write the drafts a moment after the last change.
pub fn tick(app: &mut App, ctx: &egui::Context) {
    let Some(at) = app.feat.docs.drafts.changed_at else {
        return;
    };
    let waited = at.elapsed();
    if waited >= DEBOUNCE {
        let _ = write(app, false);
    } else {
        ctx.request_repaint_after(DEBOUNCE - waited);
    }
}

/// Write now (the window is closing).
pub fn flush(app: &mut App) {
    if app.feat.docs.drafts.changed_at.is_some() || app.feat.docs.drafts.last_written.is_none() {
        let _ = write(app, false);
    }
}
