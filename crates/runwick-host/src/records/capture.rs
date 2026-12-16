//! Following transcripts with a byte cursor per session.
//!
//! The cursor sits at a line boundary and survives host restarts. A shorter file, or a file whose
//! first bytes changed, is read again from the start; stored messages are deduplicated by their
//! transcript id, so a re-read never doubles them. Sessions are read every 2 s only while their
//! run is alive, once more when it ends, and all of them at host start.

use super::db::{self, Source};
use super::locate::{self, Roots};
use super::parse::{self, Item};
use crate::host::Host;
use crate::store::Store;
use anyhow::Context as _;
use runwick_core::api::records::CaptureState;
use runwick_core::api::sessions::{SessionId, Tool};
use runwick_core::rpc::topic;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_secs(2);
/// Bytes of the file start remembered to notice a replaced file.
const HEAD: u64 = 1024;
/// A live run can consume this much backlog per poll before newly started runs get a turn.
const PASS_BYTES: u64 = 32 * 1024 * 1024;
/// Release the shared SQLite writer between groups of transcript lines. Bound rows as
/// well as bytes: compact tool events can otherwise hold the store for many seconds.
const BATCH_BYTES: u64 = 128 * 1024;
const BATCH_ITEMS: usize = 128;
/// The slow search for a missing transcript runs at most this often per session.
const SCAN_GAP: Duration = Duration::from_secs(60);
const MAX_RETRY: Duration = Duration::from_secs(60);

/// What one pass changed, for change events.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Outcome {
    pub added: usize,
    pub title_changed: bool,
    pub status_changed: bool,
    tail: Tail,
    bytes_read: u64,
}

impl Outcome {
    fn merge(&mut self, o: Outcome) {
        self.added += o.added;
        self.title_changed |= o.title_changed;
        self.status_changed |= o.status_changed;
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
enum Tail {
    #[default]
    End,
    More,
    Partial,
}

/// Transcript roots plus when each session last had a slow search.
pub struct Collector {
    pub roots: Roots,
    scans: Mutex<HashMap<SessionId, Instant>>,
    locks: Mutex<HashMap<SessionId, Weak<Mutex<()>>>>,
    ended: Mutex<EndedRuns>,
    // A finished run is no longer polled unless it still has a failed batch to recover.
    retries: Mutex<HashMap<SessionId, Retry>>,
    budget: u64,
}

#[derive(Default)]
struct EndedRuns {
    /// The scheduler drains this set into the work queue once.
    queued: HashSet<SessionId>,
    /// Consumed under the session lock, so reads already queued still get the final discovery.
    discover: HashSet<SessionId>,
    /// Kept while a final read is queued, in flight, or waiting for a failed commit to retry.
    pending: HashSet<SessionId>,
}

struct Retry {
    due: Instant,
    delay: Duration,
}

impl Collector {
    pub fn new(roots: Roots) -> Self {
        Self {
            roots,
            scans: Mutex::default(),
            locks: Mutex::default(),
            ended: Mutex::default(),
            retries: Mutex::default(),
            budget: BATCH_BYTES,
        }
    }

    pub(super) fn ended(&self, id: SessionId) {
        let mut ends = self.ended.lock().unwrap();
        ends.queued.insert(id);
        ends.discover.insert(id);
        ends.pending.insert(id);
    }

    pub(super) fn pending_ends(&self) -> Vec<SessionId> {
        self.ended.lock().unwrap().pending.iter().copied().collect()
    }

    fn completed_end(&self, id: SessionId) {
        let mut ends = self.ended.lock().unwrap();
        // A newer run can have ended while the previous read was committing.
        if !ends.discover.contains(&id) {
            ends.pending.remove(&id);
        }
    }

    fn due_ended(&self, now: Instant) -> HashSet<SessionId> {
        let mut ids = std::mem::take(&mut self.ended.lock().unwrap().queued);
        ids.extend(self.retries.lock().unwrap().iter().filter(|(_, r)| r.due <= now).map(|(id, _)| *id));
        ids
    }

    fn session_lock(&self, id: SessionId) -> Arc<Mutex<()>> {
        let mut locks = self.locks.lock().unwrap();
        if let Some(lock) = locks.get(&id).and_then(Weak::upgrade) {
            return lock;
        }
        locks.retain(|_, lock| lock.strong_count() > 0);
        let lock = Arc::new(Mutex::new(()));
        locks.insert(id, Arc::downgrade(&lock));
        lock
    }

    fn may_scan(&self, id: SessionId, force: bool) -> bool {
        let Ok(mut m) = self.scans.lock() else {
            return false;
        };
        let due = force || m.get(&id).is_none_or(|t| t.elapsed() >= SCAN_GAP);
        if due {
            m.insert(id, Instant::now());
        }
        due
    }

    /// A new provider conversation will replace the only source ID in the session row.
    /// Finish reading the stopped process's file while that ID is still available.
    pub(super) fn finish_conversation(&self, store: &Store, id: SessionId, total: &mut Outcome) -> anyhow::Result<()> {
        let lock = self.session_lock(id);
        let _guard = lock.lock().unwrap();
        loop {
            let mut committed = Outcome::default();
            match self.collect_batch(store, id, false, true, &mut committed) {
                Ok(out) => {
                    total.merge(out);
                    if out.tail != Tail::More {
                        self.completed_end(id);
                        return Ok(());
                    }
                }
                Err(error) => {
                    total.merge(committed);
                    return Err(error);
                }
            }
        }
    }

    /// One batch under the session lock held by drain.
    fn collect(&self, store: &Store, id: SessionId, running: bool, force_scan: bool) -> rusqlite::Result<Outcome> {
        // A later chunk can fail after earlier chunks have committed. Notify clients
        // about those durable messages and any title change even on the retry path.
        let mut committed = Outcome::default();
        let result = self.collect_batch(store, id, running, force_scan, &mut committed);
        match result {
            Ok(outcome) => {
                self.retries.lock().unwrap().remove(&id);
                Ok(outcome)
            }
            Err(error) => {
                // Schedule before trying to persist the status: the store itself may be
                // temporarily unavailable. Never replace a committed offset on this path.
                if !running {
                    let mut retries = self.retries.lock().unwrap();
                    let delay = retries.get(&id).map_or(POLL, |retry| (retry.delay * 2).min(MAX_RETRY));
                    retries.insert(id, Retry { due: Instant::now() + delay, delay });
                }
                let reason = format!("기록 수집 오류 · {error:#}");
                let changed = store.with(|c| {
                    c.execute(
                        "INSERT INTO record_sources (session_id, state, last_error) VALUES (?1, 'error', ?2)
                     ON CONFLICT(session_id) DO UPDATE SET state = 'error', last_error = excluded.last_error
                     WHERE state <> 'error' OR last_error IS NOT excluded.last_error",
                        rusqlite::params![id, reason],
                    )
                })?;
                Ok(Outcome { status_changed: changed > 0, ..committed })
            }
        }
    }

    fn collect_batch(
        &self,
        store: &Store,
        id: SessionId,
        running: bool,
        force_scan: bool,
        committed: &mut Outcome,
    ) -> anyhow::Result<Outcome> {
        let Some(s) = store.with(|c| db::session_row(c, id))? else {
            return Ok(Outcome::default());
        };
        let prev = store.with(|c| db::load_source(c, id))?;
        let mut src = prev.clone().unwrap_or_else(|| Source::new(CaptureState::Collecting));
        let now = runwick_core::now();
        let done = |src: &Source| Outcome {
            status_changed: prev.as_ref().is_none_or(|p| p.state != src.state || p.last_error != src.last_error),
            ..Default::default()
        };

        let conv = match (s.tool, s.conv.clone()) {
            (Tool::Shell, _) => {
                src.state = CaptureState::NotApplicable;
                store.with(|c| db::save_source(c, id, &src))?;
                return Ok(done(&src));
            }
            (_, None) => {
                // An ended session keeps no id to wait for; stored history (imported, or kept from
                // before the id was lost) is all there is, not a pending capture.
                let kept: bool = store.with(|c| {
                    c.query_row("SELECT EXISTS(SELECT 1 FROM messages WHERE session_id = ?1)", [id], |r| r.get(0))
                })?;
                src.state = if !running && kept { CaptureState::UpToDate } else { CaptureState::WaitingForId };
                store.with(|c| db::save_source(c, id, &src))?;
                return Ok(done(&src));
            }
            (_, Some(conv)) => conv,
        };
        if src.conv.as_deref() != Some(conv.as_str()) {
            // A new conversation in the same session writes a new file.
            src.conv = Some(conv.clone());
            src.path = None;
            src.rewind();
        }
        let known = match src.path.as_ref().map(PathBuf::from) {
            Some(p) => match p.metadata() {
                Ok(meta) => meta.is_file().then_some(p),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(e).context("기록 파일을 확인하지 못했어요"),
            },
            None => None,
        };
        let path = known.or_else(|| {
            // The slow search: for live runs, the first read of a session, or when asked. A session
            // already known to have no file is not searched again at every host start.
            // A short run can create its shortened project directory after its first (empty)
            // poll. Give the final read one fresh discovery before recording NoFile.
            let final_discovery = !running
                && prev
                    .as_ref()
                    .is_some_and(|p| matches!(p.state, CaptureState::Collecting | CaptureState::WaitingForId));
            let force = force_scan || final_discovery;
            let scan = (force || running || prev.is_none()) && self.may_scan(id, force);
            match s.tool {
                Tool::Claude => locate::claude_transcript(&self.roots.claude, &s.cwd, &conv, scan),
                _ => {
                    let near = s.created_at.with_timezone(&chrono::Local);
                    locate::codex_transcript(&self.roots.codex, &conv, near, scan)
                }
            }
        });
        src.last_checked_at = Some(now);
        let Some(path) = path else {
            src.path = None;
            src.last_error = None;
            // Claude writes the file with the first message; while the run is alive, keep looking.
            src.state = if running { CaptureState::Collecting } else { CaptureState::NoFile };
            store.with(|c| db::save_source(c, id, &src))?;
            return Ok(done(&src));
        };
        if src.path.as_deref() != Some(&*path.to_string_lossy()) {
            src.path = Some(path.to_string_lossy().into_owned());
            src.rewind();
        }
        let (items, tail, bytes_read) =
            read_new(&path, &mut src, s.tool, self.budget).context("기록 파일을 읽지 못했어요")?;
        let end_offset = src.offset;
        let start_offset = end_offset - bytes_read;
        let final_state = match (running, tail) {
            (true, _) | (_, Tail::More) => CaptureState::Collecting,
            (false, Tail::End) => CaptureState::UpToDate,
            (false, Tail::Partial) => CaptureState::Error,
        };
        let mut remaining = items.as_slice();
        let mut needs_title = !s.title_user_set && s.title == s.tool.label();
        loop {
            // A single JSON line can contain thousands of tool calls. Keep its start
            // checkpoint until every item commits. On retry the provider keys deduplicate
            // the committed prefix and next_seq continues from the same transaction.
            let (chunk, rest) = remaining.split_at(remaining.len().min(BATCH_ITEMS));
            src.offset = if rest.is_empty() { end_offset } else { start_offset };
            src.state = if rest.is_empty() { final_state } else { CaptureState::Collecting };
            src.last_error =
                (src.state == CaptureState::Error).then(|| "마지막 줄이 완성되지 않아 그 앞까지 수집했어요.".into());
            let (added, renamed) = store
                .tx(|tx| {
                    let added = db::store_items(tx, &s, &mut src, chunk, &now)?;
                    if added > 0 {
                        src.last_collected_at = Some(now);
                    }
                    db::save_source(tx, id, &src)?;
                    let renamed = if added > 0
                        && needs_title
                        && let Some(title) = db::first_user_text(tx, id)?.as_deref().and_then(db::title_from)
                    {
                        db::set_default_title(tx, &s, &title)?
                    } else {
                        false
                    };
                    Ok((added, renamed))
                })
                .context("수집한 기록을 저장하지 못했어요")?;
            committed.added += added;
            committed.title_changed |= renamed;
            needs_title &= !renamed;
            if rest.is_empty() {
                break;
            }
            remaining = rest;
        }
        Ok(Outcome { tail, bytes_read, status_changed: done(&src).status_changed, ..*committed })
    }
}

fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// Lines after the cursor. Moves the cursor past complete lines only; rewinds when the file
/// was truncated or replaced.
fn read_new(path: &Path, src: &mut Source, tool: Tool, budget: u64) -> std::io::Result<(Vec<Item>, Tail, u64)> {
    let mut f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    if src.offset > len || src.head_len > len {
        src.rewind();
    }
    if src.head_len > 0 {
        let mut head = vec![0u8; src.head_len as usize];
        f.read_exact(&mut head)?;
        if src.head_hash.as_deref() != Some(digest(&head).as_str()) {
            src.rewind();
        }
    }
    if src.head_len == 0 && len > 0 {
        let n = len.min(HEAD);
        let mut head = vec![0u8; n as usize];
        f.seek(SeekFrom::Start(0))?;
        f.read_exact(&mut head)?;
        src.head_len = n;
        src.head_hash = Some(digest(&head));
    }
    f.seek(SeekFrom::Start(src.offset))?;
    let mut reader = BufReader::new(f);
    let mut items = Vec::new();
    let mut line = Vec::new();
    let mut read = 0u64;
    loop {
        line.clear();
        let n = reader.read_until(b'\n', &mut line)?;
        if n == 0 {
            return Ok((items, Tail::End, read));
        }
        if line.last() != Some(&b'\n') {
            return Ok((items, Tail::Partial, read));
        }
        src.offset += n as u64;
        read += n as u64;
        let text = String::from_utf8_lossy(&line);
        let text = text.trim_end();
        if !text.is_empty() {
            items.extend(match tool {
                Tool::Claude => parse::claude_line(text),
                _ => parse::codex_line(text),
            });
        }
        if read >= budget || items.len() >= BATCH_ITEMS {
            let tail = if reader.fill_buf()?.is_empty() { Tail::End } else { Tail::More };
            return Ok((items, tail, read));
        }
    }
}

/// Tell clients what changed.
pub fn announce(host: &Host, o: Outcome) {
    let mut topics = Vec::new();
    if o.added > 0 || o.status_changed {
        topics.push(topic::MESSAGES);
    }
    if o.title_changed {
        topics.push(topic::SESSIONS);
    }
    if o.added > 0 {
        topics.push(topic::TIMELINE);
    }
    if !topics.is_empty() {
        host.bus.changed(&topics);
    }
}

/// Collect several sessions on a blocking thread.
pub async fn pass(host: &Arc<Host>, collector: &Arc<Collector>, targets: Vec<SessionId>, force_scan: bool) -> Outcome {
    let (h, c) = (host.clone(), collector.clone());
    let out =
        tokio::task::spawn_blocking(move || drain(&h.store, &c, targets, force_scan, |id| h.sessions.is_running(id)))
            .await
            .unwrap_or_default();
    announce(host, out);
    out
}

fn drain(
    store: &Store,
    collector: &Collector,
    targets: Vec<SessionId>,
    force_scan: bool,
    is_running: impl Fn(SessionId) -> bool,
) -> Outcome {
    let mut queue: VecDeque<_> = targets.into_iter().collect();
    let mut total = Outcome::default();
    let mut live_read = HashMap::<SessionId, u64>::new();
    while let Some(id) = queue.pop_front() {
        let lock = collector.session_lock(id);
        let _guard = lock.lock().unwrap();
        // A manual request may have waited behind the run's final automatic collection.
        let just_ended = {
            let mut ends = collector.ended.lock().unwrap();
            ends.queued.remove(&id);
            ends.discover.remove(&id)
        };
        let running = is_running(id);
        let mut more = false;
        match collector.collect(store, id, running, force_scan || just_ended) {
            Ok(o) => {
                // Rotate a backlog behind the other sessions between commits. A live
                // file can keep growing; stop at the live pass budget until the next poll.
                let bytes = live_read.entry(id).or_default();
                *bytes += o.bytes_read;
                more = o.tail == Tail::More && (!running || *bytes < PASS_BYTES);
                // Only the first observation of an incomplete final line schedules a
                // delayed read. Status changes once, so a torn tail cannot busy-loop.
                if !running && o.tail == Tail::Partial && o.status_changed {
                    collector.retries.lock().unwrap().insert(id, Retry { due: Instant::now() + POLL, delay: POLL });
                }
                if !running && o.tail == Tail::End && !collector.retries.lock().unwrap().contains_key(&id) {
                    collector.completed_end(id);
                }
                total.merge(o);
            }
            Err(e) => tracing::warn!(session = %id, "collecting records failed: {e}"),
        }
        if !force_scan {
            // A run can end while boot is still reading a much older transcript.
            for ended in collector.due_ended(Instant::now()) {
                if !queue.contains(&ended) {
                    queue.push_back(ended);
                }
            }
        }
        if more && !queue.contains(&id) {
            queue.push_back(id);
        }
    }
    total
}

/// Background collection: catch up everything once, then follow live runs.
pub async fn run(host: Arc<Host>, collector: Arc<Collector>) {
    let ids = host.store.with(db::agent_session_ids).unwrap_or_else(|e| {
        tracing::warn!("cannot list sessions for records: {e}");
        Vec::new()
    });
    let running: HashSet<SessionId> = host.sessions.running_ids().into_iter().collect();
    let o = pass(&host, &collector, ids, false).await;
    tracing::info!(added = o.added, "records caught up");

    let mut prev = running;
    loop {
        tokio::time::sleep(POLL).await;
        let running: HashSet<SessionId> = host.sessions.running_ids().into_iter().collect();
        // Live runs, plus runs that ended since the last pass (read to the end once more).
        let mut targets: Vec<_> = running.iter().copied().collect();
        let mut ended = collector.due_ended(Instant::now());
        ended.extend(prev.difference(&running).copied());
        targets.extend(ended.difference(&running).copied());
        prev = running;
        if !targets.is_empty() {
            pass(&host, &collector, targets, false).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;
    use runwick_core::api::records::Role;
    use std::io::Write;
    use uuid::Uuid;

    struct Fixture {
        store: Store,
        _dirs: (tempfile::TempDir, tempfile::TempDir),
        collector: Collector,
        session: SessionId,
        file: PathBuf,
    }

    /// A project, a Claude session with conversation id "conv-1" in `/w/app`, and its (empty)
    /// transcript path.
    fn fixture(tool: Tool) -> Fixture {
        let store = Store::open_in_memory().unwrap();
        let (p, w, s) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let now = crate::store::ts_to_sql(&runwick_core::now());
        store
            .with(|c| {
                c.execute(
                    "INSERT INTO projects (id, name, root, is_git, favorite, archived, created_at) VALUES (?1, 'app', '/w/app', 0, 0, 0, ?2)",
                    rusqlite::params![p, now],
                )?;
                c.execute(
                    "INSERT INTO workspaces (id, project_id, name, path, kind, archived, created_at) VALUES (?1, ?2, '기본', '/w/app', 'default', 0, ?3)",
                    rusqlite::params![w, p, now],
                )?;
                c.execute(
                    "INSERT INTO sessions (id, project_id, workspace_id, title, tool, provider_conv_id, cwd, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, 'conv-1', '/w/app', ?6)",
                    rusqlite::params![s, p, w, tool.label(), db::tool_to_sql(tool), now],
                )
            })
            .unwrap();
        let claude = tempfile::tempdir().unwrap();
        let codex = tempfile::tempdir().unwrap();
        let dir = claude.path().join("-w-app");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("conv-1.jsonl");
        let collector = Collector::new(Roots { claude: claude.path().into(), codex: codex.path().into() });
        Fixture { store, _dirs: (claude, codex), collector, session: s, file }
    }

    fn user(uuid: &str, text: &str) -> String {
        serde_json::json!({"type":"user","uuid":uuid,"timestamp":"2026-11-05T02:00:00.000Z","message":{"content":text}})
            .to_string()
            + "\n"
    }

    fn answer(uuid: &str, text: &str) -> String {
        serde_json::json!({"type":"assistant","uuid":uuid,"timestamp":"2026-11-05T02:00:05.000Z",
            "message":{"stop_reason":"end_turn","content":[{"type":"text","text":text}]}})
        .to_string()
            + "\n"
    }

    fn append(path: &Path, s: &str) {
        std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap().write_all(s.as_bytes()).unwrap();
    }

    fn texts(f: &Fixture) -> Vec<(i64, String)> {
        f.store
            .with(|c| {
                let mut st = c.prepare("SELECT seq, text FROM messages WHERE session_id = ?1 ORDER BY seq")?;
                let rows = st.query_map([f.session], |r| Ok((r.get(0)?, r.get(1)?)))?;
                rows.collect()
            })
            .unwrap()
    }

    #[test]
    fn a_short_run_discovers_its_late_shortened_directory_on_exit() {
        let f = fixture(Tool::Claude);
        assert_eq!(f.collector.collect(&f.store, f.session, true, false).unwrap().added, 0);
        let dir = f.collector.roots.claude.join("shortened-project-folder");
        std::fs::create_dir_all(&dir).unwrap();
        let transcript = dir.join("conv-1.jsonl");
        append(&transcript, &user("u", "질문"));
        append(&transcript, &answer("a", "답변"));
        let collected = drain(&f.store, &f.collector, vec![f.session], false, |_| false);
        assert_eq!(collected.added, 2);
        assert_eq!(f.store.with(|c| db::load_source(c, f.session)).unwrap().unwrap().state, CaptureState::UpToDate);
    }

    #[test]
    fn an_end_signal_discovers_a_fast_second_run_after_a_previous_missing_file() {
        for conversation in ["conv-1", "new-conversation"] {
            let f = fixture(Tool::Claude);
            f.collector.ended(f.session);
            let pending = || f.collector.due_ended(Instant::now()).into_iter().collect();
            assert_eq!(drain(&f.store, &f.collector, pending(), false, |_| false).added, 0);
            assert_eq!(f.store.with(|c| db::load_source(c, f.session)).unwrap().unwrap().state, CaptureState::NoFile);
            f.store
                .with(|c| {
                    c.execute(
                        "UPDATE sessions SET provider_conv_id=?1 WHERE id=?2",
                        rusqlite::params![conversation, f.session],
                    )
                })
                .unwrap();
            let dir = f.collector.roots.claude.join("shortened-project-folder");
            std::fs::create_dir_all(&dir).unwrap();
            let file = dir.join(format!("{conversation}.jsonl"));
            append(&file, &user("u", "다시 시작한 질문"));
            append(&file, &answer("a", "완료"));
            // The second run ends before its first live poll, with either the same provider
            // conversation (resume) or a new one. No subsequent manual collect is required.
            f.collector.ended(f.session);
            assert_eq!(drain(&f.store, &f.collector, pending(), false, |_| false).added, 2);
            assert!(f.collector.due_ended(Instant::now()).is_empty());
            assert_eq!(f.store.with(|c| db::load_source(c, f.session)).unwrap().unwrap().state, CaptureState::UpToDate);
        }
    }

    #[test]
    fn switching_conversations_finishes_the_old_file_even_after_a_partial_commit() {
        let f = fixture(Tool::Claude);
        for i in 0..BATCH_ITEMS {
            append(&f.file, &user(&format!("old-{i}"), &format!("첫 대화 {i}")));
        }
        append(&f.file, &answer("old-final", "첫 대화의 마지막 답변"));
        f.store
            .with(|c| {
                c.execute_batch(
            "CREATE TEMP TRIGGER fail_final_read BEFORE INSERT ON messages WHEN NEW.text='첫 대화의 마지막 답변'
             BEGIN SELECT RAISE(ABORT, 'interrupted final read'); END"
        )
            })
            .unwrap();
        let mut out = Outcome::default();
        assert!(f.collector.finish_conversation(&f.store, f.session, &mut out).is_err());
        assert_eq!(out.added, BATCH_ITEMS);
        f.store.with(|c| c.execute_batch("DROP TRIGGER fail_final_read")).unwrap();
        f.collector.finish_conversation(&f.store, f.session, &mut out).unwrap();
        assert_eq!(out.added, BATCH_ITEMS + 1);

        f.store.with(|c| c.execute("UPDATE sessions SET provider_conv_id='conv-2' WHERE id=?1", [f.session])).unwrap();
        append(&f.file.with_file_name("conv-2.jsonl"), &answer("new", "두 번째 대화"));
        f.collector.ended(f.session);
        assert_eq!(drain(&f.store, &f.collector, vec![f.session], false, |_| false).added, 1);
        let rows = texts(&f);
        assert_eq!(rows.len(), BATCH_ITEMS + 2);
        assert_eq!(rows.first().unwrap().1, "첫 대화 0");
        assert_eq!(rows.last().unwrap().1, "두 번째 대화");
    }

    #[tokio::test]
    async fn idle_shutdown_flushes_only_pending_runs_and_reopens_after_a_write_failure() {
        let Fixture { store, _dirs, collector, session, file } = fixture(Tool::Claude);
        let host = Host::new(
            runwick_core::api::host::HostInfo {
                host_id: Uuid::new_v4(),
                device_name: "test".into(),
                version: String::new(),
                os: String::new(),
                arch: String::new(),
                home: String::new(),
                started_at: runwick_core::now(),
                pid: std::process::id(),
                client_id: 0,
                build: String::new(),
            },
            store,
        );
        let collector = host.records.get_or_init(|| Arc::new(collector));
        let historical = Uuid::new_v4();
        let insert =
            "INSERT INTO sessions (id, project_id, workspace_id, title, tool, provider_conv_id, cwd, created_at)
            SELECT ?1,project_id,workspace_id,title,tool,'historical',cwd,created_at FROM sessions WHERE id=?2";
        host.store.with(|c| c.execute(insert, rusqlite::params![historical, session])).unwrap();
        append(&file.with_file_name("historical.jsonl"), &answer("old", "not a shutdown target"));
        append(&file, &answer("last", "final answer"));
        collector.ended(session);
        // The polling loop has already dequeued the final read.
        assert!(collector.due_ended(Instant::now()).contains(&session));
        let fault =
            "CREATE TEMP TRIGGER no_commit BEFORE INSERT ON messages BEGIN SELECT RAISE(ABORT,'write failed'); END";
        host.store.with(|c| c.execute_batch(fault)).unwrap();
        assert!(crate::meta::shutdown(&host, false).await.is_err());
        assert_eq!(collector.pending_ends(), [session]);
        host.store.with(|c| c.execute_batch("DROP TRIGGER no_commit")).unwrap();
        let report = crate::meta::shutdown(&host, false).await.unwrap();
        assert!(report.stopped.is_empty());
        assert_eq!(host.store.with(|c| db::latest_answer(c, session)).unwrap().unwrap().text, "final answer");
        assert!(host.store.with(|c| db::load_source(c, historical)).unwrap().is_none());
    }

    #[test]
    fn missing_file_then_incremental_lines_and_partial_line() {
        let f = fixture(Tool::Claude);
        let o = f.collector.collect(&f.store, f.session, false, false).unwrap();
        assert_eq!(o.added, 0);
        let src = f.store.with(|c| db::load_source(c, f.session)).unwrap().unwrap();
        assert_eq!(src.state, CaptureState::NoFile);

        append(&f.file, &user("u1", "만료 시각 확인해줘"));
        // Half of the next line: not read until it is complete.
        let a = answer("a1", "원인을 찾았습니다");
        append(&f.file, &a[..10]);
        let o = f.collector.collect(&f.store, f.session, true, false).unwrap();
        assert_eq!(o.added, 1);
        assert!(o.title_changed, "default title replaced by the first message");
        append(&f.file, &a[10..]);
        let o = f.collector.collect(&f.store, f.session, true, false).unwrap();
        assert_eq!(o.added, 1);
        assert_eq!(texts(&f), vec![(0, "만료 시각 확인해줘".into()), (1, "원인을 찾았습니다".into())]);
        let title: String = f.store.with(|c| c.query_row("SELECT title FROM sessions", [], |r| r.get(0))).unwrap();
        assert_eq!(title, "만료 시각 확인해줘");
        let src = f.store.with(|c| db::load_source(c, f.session)).unwrap().unwrap();
        assert_eq!(src.state, CaptureState::Collecting);
        assert!(src.turn_ended_at.is_some());
    }

    #[test]
    fn an_ended_session_without_an_id_waits_only_while_it_has_no_history() {
        let f = fixture(Tool::Codex);
        let state = |f: &Fixture| f.store.with(|c| db::load_source(c, f.session)).unwrap().unwrap().state;
        f.store.with(|c| c.execute("UPDATE sessions SET provider_conv_id = NULL", [])).unwrap();
        f.collector.collect(&f.store, f.session, true, false).unwrap();
        assert_eq!(state(&f), CaptureState::WaitingForId);
        f.collector.collect(&f.store, f.session, false, false).unwrap();
        assert_eq!(state(&f), CaptureState::WaitingForId, "nothing stored yet");
        // Kept history (e.g. imported) is all there is once the run has ended.
        f.store
            .with(|c| {
                let s = db::session_row(c, f.session)?.unwrap();
                let mut src = db::load_source(c, f.session)?.unwrap();
                db::store_items(
                    c,
                    &s,
                    &mut src,
                    &[Item::Message(parse::Parsed {
                        key: "u1".into(),
                        role: Role::User,
                        text: "이전 기록".into(),
                        at: runwick_core::now(),
                        sidechain: false,
                        tool_name: None,
                    })],
                    &runwick_core::now(),
                )
            })
            .unwrap();
        f.collector.collect(&f.store, f.session, true, false).unwrap();
        assert_eq!(state(&f), CaptureState::WaitingForId, "a running session can still report its id");
        f.collector.collect(&f.store, f.session, false, false).unwrap();
        assert_eq!(state(&f), CaptureState::UpToDate);
        let shown = |running: &[SessionId]| {
            let filter = db::StatusFilter { project_id: None, session_id: Some(f.session) };
            f.store.with(|c| db::statuses(c, &filter, running)).unwrap()[0].state
        };
        assert_eq!(shown(&[]), CaptureState::UpToDate);
        assert_eq!(shown(&[f.session]), CaptureState::WaitingForId);
    }

    #[test]
    fn cursor_survives_a_new_collector_and_rewrites_are_deduplicated() {
        let f = fixture(Tool::Claude);
        append(&f.file, &user("u1", "첫 질문"));
        append(&f.file, &answer("a1", "첫 답"));
        f.collector.collect(&f.store, f.session, false, false).unwrap();
        // Host restart: a fresh collector continues from the stored cursor.
        let again = Collector::new(f.collector.roots.clone());
        append(&f.file, &user("u2", "둘째 질문"));
        let o = again.collect(&f.store, f.session, false, false).unwrap();
        assert_eq!(o.added, 1);

        // The CLI rewrites the file (same messages, different first bytes, shorter): read again
        // from the start without duplicates; the new message is added once.
        std::fs::write(&f.file, user("u1", "첫 질문") + &user("u3", "셋째")).unwrap();
        let o = again.collect(&f.store, f.session, false, false).unwrap();
        assert_eq!(o.added, 1);
        assert_eq!(texts(&f).len(), 4);
        let o = again.collect(&f.store, f.session, false, false).unwrap();
        assert_eq!(o.added, 0);
        let src = f.store.with(|c| db::load_source(c, f.session)).unwrap().unwrap();
        assert_eq!(src.state, CaptureState::UpToDate);
    }

    #[test]
    fn ended_sessions_finish_multiple_batches_and_retry_an_incomplete_tail_once() {
        let mut f = fixture(Tool::Claude);
        let line = user("first", "첫 메시지");
        f.collector.budget = line.len() as u64;
        append(&f.file, &line);
        let read = || f.collector.collect(&f.store, f.session, false, false).unwrap();
        assert_eq!(read().tail, Tail::End, "the line ends exactly at the budget");
        append(&f.file, &user("second", "다음 메시지"));
        append(&f.file, &line.replace("first", "third"));
        append(&f.file, &answer("last", "마지막 완성 답변"));
        append(&f.file, user("torn", "마저 쓰는 중").trim_end_matches('\n'));
        let out = drain(&f.store, &f.collector, vec![f.session], false, |_| false);
        assert_eq!(out.added, 3);
        assert_eq!(texts(&f).last().unwrap().1, "마지막 완성 답변");
        let status = || f.store.with(|c| db::load_source(c, f.session)).unwrap().unwrap();
        let incomplete = status();
        assert_eq!(incomplete.state, CaptureState::Error);
        assert!(f.collector.due_ended(Instant::now()).is_empty());
        assert!(f.collector.due_ended(Instant::now() + POLL).contains(&f.session));
        assert_eq!(drain(&f.store, &f.collector, vec![f.session], false, |_| false).added, 0);
        assert_eq!(status().offset, incomplete.offset);
        assert!(f.collector.due_ended(Instant::now() + POLL).is_empty());
        append(&f.file, "\n");
        assert_eq!(read().added, 1);
        assert_eq!(status().state, CaptureState::UpToDate);
        assert_eq!(texts(&f).len(), 5);
    }

    #[test]
    fn ended_sessions_take_turns_and_reach_their_own_final_answer() {
        let mut f = fixture(Tool::Claude);
        f.collector.budget = 1;
        let other = Uuid::new_v4();
        f.store
            .with(|c| {
                c.execute(
            "INSERT INTO sessions (id, project_id, workspace_id, title, tool, provider_conv_id, cwd, created_at)
             SELECT ?1, project_id, workspace_id, title, tool, 'conv-2', cwd, created_at FROM sessions WHERE id=?2",
            rusqlite::params![other, f.session])
            })
            .unwrap();
        for file in [&f.file, &f.file.with_file_name("conv-2.jsonl")] {
            append(file, &user("u", "질문"));
            append(file, &answer("a", "마지막 답변"));
        }
        // The second session finishes during the first batch of a startup catch-up.
        let finished = std::cell::Cell::new(false);
        let out = drain(&f.store, &f.collector, vec![f.session], false, |_| {
            if !finished.replace(true) {
                f.collector.ended(other);
            }
            false
        });
        assert_eq!(out.added, 4);
        let order = f
            .store
            .with(|c| {
                c.prepare("SELECT session_id FROM messages ORDER BY rid")?
                    .query_map([], |r| r.get::<_, Uuid>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()
            })
            .unwrap();
        assert_eq!(order, [f.session, other, f.session, other]);
        let q = super::super::SearchQuery { text: "마지막".into(), ..Default::default() };
        let found = super::super::search::search(&f.store, &q, super::super::search::Among::All).unwrap();
        assert_eq!(found.total, 2);
        for hit in found.hits {
            let msg = hit.message;
            let answer = f.store.with(|c| db::latest_answer(c, msg.session_id)).unwrap().unwrap();
            assert_eq!(answer.id, msg.id);
            let pin = runwick_core::api::records::NewPin {
                source: runwick_core::api::records::PinSource::Message { message_id: msg.id },
                title: None,
                note: None,
            };
            assert_eq!(super::super::pins::create(&f.store, &pin).unwrap().0.message_id, Some(msg.id));
        }
    }

    #[test]
    fn a_failed_batch_rolls_back_the_cursor_together_with_messages() {
        let f = fixture(Tool::Claude);
        append(&f.file, &user("u", "시작"));
        f.collector.collect(&f.store, f.session, true, false).unwrap();
        let cursor = || f.store.with(|c| db::load_source(c, f.session)).unwrap().unwrap().offset;
        let before = cursor();
        append(&f.file, &answer("a", "다시 읽기"));
        f.store.with(|c| c.execute_batch("CREATE TEMP TRIGGER fail_capture BEFORE INSERT ON messages BEGIN SELECT RAISE(ABORT,'injected write failure'); END")).unwrap();
        assert!(f.collector.collect(&f.store, f.session, false, false).unwrap().status_changed);
        assert_eq!(f.store.with(|c| db::load_source(c, f.session)).unwrap().unwrap().state, CaptureState::Error);
        assert_eq!(cursor(), before);
        f.store.with(|c| c.execute_batch("DROP TRIGGER fail_capture")).unwrap();
        assert_eq!(f.collector.collect(&f.store, f.session, false, false).unwrap().added, 1);
        assert_eq!(texts(&f).last().unwrap().1, "다시 읽기");
    }

    #[test]
    fn a_waiting_manual_request_observes_the_run_after_the_final_automatic_read() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let f = fixture(Tool::Claude);
        append(&f.file, &answer("end", "마지막 답변"));
        let running = AtomicBool::new(true);
        let lock = f.collector.session_lock(f.session);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let automatic = lock.lock().unwrap();
            let manual = scope.spawn(|| {
                tx.send(()).unwrap();
                drain(&f.store, &f.collector, vec![f.session], true, |_| {
                    assert!(lock.try_lock().is_err(), "sample the run under the session lock");
                    running.load(Ordering::Acquire)
                })
            });
            rx.recv().unwrap();
            running.store(false, Ordering::Release);
            assert_eq!(f.collector.collect(&f.store, f.session, false, false).unwrap().added, 1);
            drop(automatic);
            assert_eq!(manual.join().unwrap().added, 0);
        });
        let status = f.store.with(|c| db::load_source(c, f.session)).unwrap().unwrap();
        assert_eq!(status.state, CaptureState::UpToDate);
    }

    #[tokio::test]
    async fn the_background_loop_retries_ended_file_and_commit_failures_until_the_last_answer_is_saved() {
        let Fixture { store, _dirs, collector, session, file } = fixture(Tool::Claude);
        append(&file, &user("first", "처음"));
        collector.collect(&store, session, false, false).unwrap();
        let before = store.with(|c| db::load_source(c, session)).unwrap().unwrap().offset;
        append(&file, &answer("last", "마지막 답변"));
        let actual = file.with_extension("saved");
        std::fs::rename(&file, &actual).unwrap();
        std::os::unix::fs::symlink(&file, &file).unwrap();
        store
            .with(|c| {
                c.execute_batch(
                    "CREATE TEMP TRIGGER fail_last BEFORE INSERT ON messages BEGIN SELECT RAISE(ABORT,'injected'); END",
                )
            })
            .unwrap();

        let host = Host::new(
            runwick_core::api::host::HostInfo {
                host_id: Uuid::new_v4(),
                device_name: "test".into(),
                version: "test".into(),
                os: "test".into(),
                arch: "test".into(),
                home: String::new(),
                started_at: runwick_core::now(),
                pid: std::process::id(),
                client_id: 0,
                build: String::new(),
            },
            store,
        );
        let collector = Arc::new(collector);
        let task = tokio::spawn(run(host.clone(), collector.clone()));
        let source = || host.store.with(|c| db::load_source(c, session)).unwrap().unwrap();
        let wait = async |check: &dyn Fn() -> bool| {
            tokio::time::timeout(Duration::from_secs(12), async {
                while !check() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap()
        };
        wait(&|| source().last_error.as_deref().is_some_and(|s| s.contains("기록 파일"))).await;
        assert_eq!(source().offset, before);
        assert!(collector.due_ended(Instant::now()).is_empty(), "no immediate retry");
        std::fs::rename(&actual, &file).unwrap();
        wait(&|| source().last_error.as_deref().is_some_and(|s| s.contains("injected"))).await;
        assert_eq!(source().offset, before);
        assert_eq!(collector.retries.lock().unwrap()[&session].delay, POLL * 2);
        host.store.with(|c| c.execute_batch("DROP TRIGGER fail_last")).unwrap();
        wait(&|| source().state == CaptureState::UpToDate).await;
        task.abort();
        assert!(collector.retries.lock().unwrap().is_empty());
        assert_eq!(host.store.with(|c| db::latest_answer(c, session)).unwrap().unwrap().text, "마지막 답변");
        assert_eq!(source().offset, file.metadata().unwrap().len());
    }

    #[test]
    fn a_long_line_resumes_after_a_later_chunk_fails_without_skipping_or_resequencing() {
        let f = fixture(Tool::Claude);
        append(&f.file, &user("first", "처음"));
        f.collector.collect(&f.store, f.session, true, false).unwrap();
        let start = f.file.metadata().unwrap().len();
        let blocks = (0..BATCH_ITEMS * 3)
            .map(|n| serde_json::json!({"type":"tool_use","name":format!("tool-{n}")}))
            .collect::<Vec<_>>();
        append(
            &f.file,
            &(serde_json::json!({"type":"assistant","uuid":"many","timestamp":"2026-11-05T02:00:00Z",
            "message":{"content":blocks}})
            .to_string()
                + "\n"),
        );
        append(&f.file, &answer("end", "마지막"));
        let failed_key = format!("many#{}", BATCH_ITEMS + 1);
        f.store
            .with(|c| {
                c.execute_batch(&format!(
                    "CREATE TEMP TRIGGER later_chunk BEFORE INSERT ON messages WHEN NEW.provider_msg_id='{failed_key}'
             BEGIN SELECT RAISE(ABORT,'injected'); END;"
                ))
            })
            .unwrap();
        let partial = f.collector.collect(&f.store, f.session, false, false).unwrap();
        assert_eq!(partial.added, BATCH_ITEMS);
        let src = f.store.with(|c| db::load_source(c, f.session)).unwrap().unwrap();
        assert_eq!((src.state, src.offset, src.next_seq), (CaptureState::Error, start, BATCH_ITEMS as i64 + 1));
        assert_eq!(texts(&f).len(), BATCH_ITEMS + 1);
        f.store.with(|c| c.execute_batch("DROP TRIGGER later_chunk")).unwrap();

        // Simulate a restarted host. It replays the line from its committed start,
        // ignores the already durable provider IDs, then drains the following line.
        let fresh = Collector::new(f.collector.roots.clone());
        let out = drain(&f.store, &fresh, vec![f.session], true, |_| true);
        assert_eq!(out.added, BATCH_ITEMS * 2 + 1);
        let all = texts(&f);
        assert_eq!(all.len(), BATCH_ITEMS * 3 + 2);
        for (i, (seq, _)) in all.iter().enumerate() {
            assert_eq!(*seq, i as i64);
        }
        assert_eq!(all.last().unwrap().1, "마지막");
        let src = f.store.with(|c| db::load_source(c, f.session)).unwrap().unwrap();
        assert_eq!(src.offset, f.file.metadata().unwrap().len());
        assert!(src.turn_ended_at.is_some());
        assert_eq!(drain(&f.store, &fresh, vec![f.session], false, |_| false).added, 0);
        assert_eq!(f.store.with(|c| db::load_source(c, f.session)).unwrap().unwrap().state, CaptureState::UpToDate);
    }

    #[test]
    fn production_budget_and_overlapping_requests_keep_the_last_answer_once() {
        let f = fixture(Tool::Claude);
        let mut padding = vec![b' '; BATCH_BYTES as usize];
        *padding.last_mut().unwrap() = b'\n';
        std::fs::write(&f.file, padding).unwrap();
        append(&f.file, &answer("end", "마지막 답변"));
        let out = f.collector.collect(&f.store, f.session, false, false).unwrap();
        assert_eq!((out.added, out.tail), (0, Tail::More));
        assert_eq!(f.store.with(|c| db::load_source(c, f.session)).unwrap().unwrap().state, CaptureState::Collecting);
        std::thread::scope(|scope| {
            let read = || drain(&f.store, &f.collector, vec![f.session], false, |_| false);
            let manual = scope.spawn(read);
            assert_eq!(read().added + manual.join().unwrap().added, 1);
        });
        assert_eq!(texts(&f), vec![(0, "마지막 답변".into())]);
        let src = f.store.with(|c| db::load_source(c, f.session)).unwrap().unwrap();
        assert_eq!(src.offset, f.file.metadata().unwrap().len());
        assert_eq!(src.state, CaptureState::UpToDate);
    }

    #[test]
    fn codex_sessions_are_found_by_thread_id() {
        let f = fixture(Tool::Codex);
        let day = chrono::Local::now();
        let dir = f.collector.roots.codex.join(day.format("%Y/%m/%d").to_string());
        std::fs::create_dir_all(&dir).unwrap();
        let line = serde_json::json!({"timestamp":"2026-11-05T02:00:00.000Z","type":"response_item",
            "payload":{"type":"message","role":"assistant","id":"r1","content":[{"type":"output_text","text":"재시도 상한을 60초로"}]}});
        std::fs::write(dir.join("rollout-2026-11-05T11-00-00-conv-1.jsonl"), format!("{line}\n")).unwrap();
        let o = f.collector.collect(&f.store, f.session, false, false).unwrap();
        assert_eq!(o.added, 1);
        let role: String = f.store.with(|c| c.query_row("SELECT role FROM messages", [], |r| r.get(0))).unwrap();
        assert_eq!(role, db::role_to_sql(Role::Assistant));
    }
}
