//! The last screen of each session, kept on disk so it can be shown again after the host or the
//! computer restarts ("화면과 기록은 복원했고"). Saved at most every few seconds while output
//! changes, and when the run ends. Files are private to the user (0600) and hold a bounded
//! amount of scrollback.

use super::term::{HostTerm, Size};
use runwick_core::api::sessions::SessionId;
use std::collections::HashMap;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Scrollback lines kept in a saved screen.
pub const HISTORY: usize = 2000;
/// Minimum time between saves of a session that keeps printing.
pub const SAVE_GAP: Duration = Duration::from_secs(15);

/// Flush a burst after its last terminal change, including cursor and mode traffic.
const SAVE_QUIET: Duration = Duration::from_secs(1);
const SAVE_RETRY: Duration = Duration::from_secs(2);

pub(super) struct Snapshot {
    version: u64,
    size: Size,
    bytes: Vec<u8>,
}

impl Snapshot {
    pub(super) fn persist(self, rt: &super::rt::Rt) {
        let result = save(rt.id, self.version, self.size, &self.bytes);
        let mut st = rt.lock();
        st.screen.saves.completed(self.version, result.is_ok(), Instant::now());
        st.release_screen();
        if let Err(e) = result {
            tracing::warn!(session = %rt.id, "cannot save the screen: {e}");
        }
    }
}

#[derive(Default)]
struct SaveState {
    version: u64,
    saved: Option<u64>,
    first_change: Option<Instant>,
    last_change: Option<Instant>,
    retry_at: Option<Instant>,
}

impl SaveState {
    fn pristine(&self) -> bool {
        self.version == 0 && self.saved.is_none() && self.first_change.is_none()
    }

    fn changed(&mut self, now: Instant) {
        self.version += 1;
        self.first_change.get_or_insert(now);
        self.last_change = Some(now);
    }

    fn deadline(&self) -> Option<Instant> {
        let normal = (self.first_change? + SAVE_GAP).min(self.last_change? + SAVE_QUIET);
        Some(self.retry_at.map_or(normal, |retry| normal.max(retry)))
    }

    fn completed(&mut self, version: u64, success: bool, now: Instant) {
        if self.saved.is_some_and(|v| v >= version) {
            return;
        }
        if success {
            self.saved = Some(version);
            self.first_change = (version < self.version).then_some(now);
            self.retry_at = None;
        } else {
            self.first_change.get_or_insert(now);
            self.last_change.get_or_insert(now);
            self.retry_at = Some(now + SAVE_RETRY);
        }
    }
}

/// The PTY parser and both grids are needed while attached or while a reader can still
/// produce bytes. Once an idle terminal is saved, keep just its dimensions and version.
pub(super) struct Screen {
    id: SessionId,
    size: Size,
    model: Option<Box<HostTerm>>,
    saves: SaveState,
}

impl Screen {
    pub fn new(id: SessionId, size: Size) -> Self {
        Self { id, size, model: Some(Box::new(HostTerm::new(size))), saves: SaveState::default() }
    }

    pub fn size(&self) -> Size {
        self.size
    }

    /// Active readers and attachments hold the model resident.
    pub fn model(&self) -> &HostTerm {
        self.model.as_deref().expect("a live terminal has a model")
    }

    pub fn model_mut(&mut self) -> &mut HostTerm {
        self.model.as_deref_mut().expect("a live terminal has a model")
    }

    pub fn changed(&mut self) {
        self.saves.changed(Instant::now());
    }

    /// A start can fail before a single byte arrives. Checkpoint its initial dimensions
    /// too, so an unattached failed run does not retain two empty, potentially large grids.
    pub fn checkpoint_if_new(&mut self) {
        if self.saves.pristine() {
            self.changed();
        }
    }

    pub fn resize(&mut self, size: Size) {
        self.model_mut().resize(size);
        self.size = size;
        self.changed();
    }

    pub fn restored(&mut self, bytes: &[u8]) {
        self.model_mut().advance(bytes);
        self.saves.saved = Some(self.saves.version);
    }

    fn read_model(&self) -> std::io::Result<Box<HostTerm>> {
        let data = std::fs::read(path(self.id))?;
        let (size, bytes) = parse(&data).ok_or_else(|| std::io::Error::other("저장된 화면을 읽을 수 없어요"))?;
        let mut model = Box::new(HostTerm::new(size));
        model.advance(bytes);
        Ok(model)
    }

    pub fn restore(&mut self) -> std::io::Result<()> {
        if self.model.is_none() {
            let model = if self.saves.pristine() { Box::new(HostTerm::new(self.size)) } else { self.read_model()? };
            self.size = model.size();
            self.model = Some(model);
        }
        Ok(())
    }

    pub fn text(&self, history: usize) -> std::io::Result<String> {
        match &self.model {
            Some(model) => Ok(model.text(history)),
            None if self.saves.pristine() => Ok(String::new()),
            None => Ok(self.read_model()?.text(history)),
        }
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.saves.deadline()
    }

    pub fn snapshot_if_changed(&mut self) -> Option<Snapshot> {
        (self.saves.saved != Some(self.saves.version)).then(|| Snapshot {
            version: self.saves.version,
            size: self.size,
            bytes: self.model_mut().snapshot_with_history(HISTORY),
        })
    }

    pub fn release_if_recoverable(&mut self, never_started: bool) {
        // A preview without a screen file can reconstruct the initial blank grids at this
        // size. Once a run exists, even a version-zero final save must succeed first.
        if self.saves.saved == Some(self.saves.version) || (never_started && self.saves.pristine()) {
            self.model = None;
        }
    }
}

fn dir() -> PathBuf {
    runwick_core::paths::home().join("screens")
}

fn path(id: SessionId) -> PathBuf {
    dir().join(format!("{id}.term"))
}

/// The newest content version of one session on disk (`None`: not saved by this process).
type Slot = Arc<Mutex<Option<u64>>>;

/// Per session: the newest content version on disk. The live loop and the end of a run may
/// save at the same time; saves of one session take turns, and an older snapshot that comes
/// second never replaces a newer one.
fn slot(id: SessionId) -> Slot {
    static SLOTS: OnceLock<Mutex<HashMap<SessionId, Slot>>> = OnceLock::new();
    let mut slots = SLOTS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    slots.entry(id).or_default().clone()
}

/// Forget the saved screen of a session that is gone.
pub fn remove(id: SessionId) {
    let _ = std::fs::remove_file(path(id));
}

/// Write `<cols> <rows>\n` followed by snapshot bytes, replacing the previous file atomically.
/// `version` orders snapshots of one session (its content counter when taken).
pub fn save(id: SessionId, version: u64, size: Size, snapshot: &[u8]) -> std::io::Result<()> {
    save_in(&dir(), id, version, size, snapshot)
}

fn save_in(dir: &Path, id: SessionId, version: u64, size: Size, snapshot: &[u8]) -> std::io::Result<()> {
    let slot = slot(id);
    let mut saved = slot.lock().unwrap_or_else(|e| e.into_inner());
    if saved.is_some_and(|v| v >= version) {
        return Ok(()); // This version or a newer screen is already on disk.
    }
    std::fs::create_dir_all(dir)?;
    // A name of its own: another host process on the same folder may be saving too.
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let tmp = dir.join(format!("{id}.{}.{}.tmp", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    let written = (|| {
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        writeln!(f, "{} {}", size.cols, size.rows)?;
        f.write_all(snapshot)?;
        f.sync_data()?;
        std::fs::rename(&tmp, dir.join(format!("{id}.term")))
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written?;
    *saved = Some(version);
    Ok(())
}

pub fn load(id: SessionId) -> Option<(Size, Vec<u8>)> {
    let data = std::fs::read(path(id)).ok()?;
    let (size, snapshot) = parse(&data)?;
    Some((size, snapshot.to_vec()))
}

fn parse(data: &[u8]) -> Option<(Size, &[u8])> {
    let nl = data.iter().position(|b| *b == b'\n')?;
    let header = std::str::from_utf8(&data[..nl]).ok()?;
    let (c, r) = header.split_once(' ')?;
    let size = Size::clamped(c.parse().ok()?, r.parse().ok()?);
    Some((size, &data[nl + 1..]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::term::HostTerm;

    #[test]
    fn burst_saves_after_last_change_and_continuous_output_still_checkpoints() {
        let mut saves = SaveState::default();
        let start = Instant::now();
        for i in 0..12 {
            let now = start + Duration::from_millis(i * 110);
            saves.changed(now);
            assert_eq!(saves.deadline(), Some(now + SAVE_QUIET));
        }
        // The printable-output activity indicator stays idle during cursor moves. Only the
        // screen's own timer follows those changes.
        let deadline = saves.deadline().unwrap();
        saves.completed(12, true, deadline);
        assert_eq!(saves.deadline(), None);

        for i in 0..=150 {
            saves.changed(deadline + Duration::from_millis(i * 100));
        }
        assert_eq!(saves.deadline(), Some(deadline + SAVE_GAP));
    }

    #[test]
    fn failed_and_out_of_order_screen_writes_keep_newer_changes_pending() {
        let mut saves = SaveState::default();
        let now = Instant::now();
        saves.changed(now);
        saves.completed(1, false, now + SAVE_QUIET);
        assert_eq!(saves.saved, None);
        assert_eq!(saves.deadline(), Some(now + SAVE_QUIET + SAVE_RETRY));
        let retry = saves.deadline().unwrap();
        saves.changed(retry);
        saves.completed(1, true, retry);
        assert_eq!(saves.saved, Some(1));
        assert_eq!(saves.deadline(), Some(retry + SAVE_QUIET));
        saves.completed(2, true, retry + SAVE_QUIET);
        saves.completed(1, false, retry + SAVE_QUIET);
        assert_eq!(saves.saved, Some(2));
        assert_eq!(saves.deadline(), None);
    }

    #[test]
    fn untouched_preview_restores_blank_at_its_original_size_without_a_screen_file() {
        let size = Size::clamped(160, 50);
        let mut screen = Screen::new(uuid::Uuid::new_v4(), size);
        let initial = screen.model_mut().snapshot();
        screen.release_if_recoverable(true);
        assert!(screen.model.is_none());
        assert!(screen.text(100).unwrap().is_empty());
        assert!(screen.model.is_none(), "reading empty text does not recreate the grids");
        screen.restore().unwrap();
        assert_eq!(screen.model().size(), size);
        assert_eq!(screen.model_mut().snapshot(), initial);
        screen.model_mut().advance(b"new run");
        screen.changed();
        screen.release_if_recoverable(true);
        assert_eq!(screen.model().text(0), "new run");
    }

    #[test]
    fn version_zero_from_a_run_or_failed_or_existing_checkpoint_is_not_a_blank_preview() {
        let mut screen = Screen::new(uuid::Uuid::new_v4(), Size::clamped(80, 24));
        screen.release_if_recoverable(false);
        assert!(screen.model.is_some(), "a silent run still has a final checkpoint to write");
        screen.saves.completed(0, false, Instant::now());
        screen.release_if_recoverable(true);
        assert!(screen.model.is_some(), "a failed save remains pending");
        screen.restored(b"saved content");
        screen.release_if_recoverable(true);
        assert!(screen.model.is_none());
        assert!(screen.restore().is_err(), "unreadable saved content is never silently replaced with blank grids");
    }

    #[test]
    fn release_waits_for_the_reader_last_attachment_and_a_successful_save() {
        use crate::host::Client;
        use crate::sessions::rt::{Attachment, Rt};
        use runwick_core::api::sessions::{Phase, StartErrorKind, Tool};

        let rt = Rt::new(uuid::Uuid::new_v4(), Tool::Shell, Size::clamped(80, 24));
        let mut st = rt.lock();
        st.phase = Phase::Exited;
        st.run_seq = 1;
        st.unread = true;
        st.exit_code = Some(17);
        st.error = Some((StartErrorKind::SpawnFailed, "test error".into()));
        st.leftovers = vec!["remaining process".into()];
        let hangul = "한".as_bytes();
        st.screen.model_mut().advance(&hangul[..2]);
        st.screen.changed();
        st.release_screen();
        assert!(st.screen.model.is_some());

        st.screen.saves.completed(1, true, Instant::now());
        st.release_screen();
        assert!(st.screen.model.is_some(), "the PTY reader can still produce trailing output");
        st.screen.model_mut().advance(&hangul[2..]);
        assert_eq!(st.screen.model().text(0), "한", "the reader's pending UTF-8 prefix survives");
        st.screen.changed();
        st.screen.saves.completed(2, true, Instant::now());
        st.drained_run = 1;
        let (tx, _) = tokio::sync::mpsc::unbounded_channel();
        st.attached.push(Attachment {
            client: Arc::new(Client::new(7, tx)),
            interactive: true,
            input_run: None,
            observed: false,
            viewing: true,
        });
        st.release_screen();
        assert!(st.screen.model.is_some(), "still attached");

        st.attached.clear();
        st.screen.changed();
        st.screen.saves.completed(3, false, Instant::now());
        st.release_screen();
        assert!(st.screen.model.is_some(), "unsaved output stays resident");
        st.screen.saves.completed(3, true, Instant::now());
        st.launch_pending = true;
        st.release_screen();
        assert!(st.screen.model.is_some(), "detach while committing a start must keep the reader's model");
        st.launch_pending = false;
        st.release_screen();
        assert!(st.screen.model.is_none());
        assert_eq!(st.screen.size(), Size::clamped(80, 24));
        assert!(st.unread);
        assert_eq!(st.exit_code, Some(17));
        assert_eq!(st.error.as_ref().unwrap().1, "test error");
        assert_eq!(st.leftovers, ["remaining process"]);
    }

    #[test]
    fn saved_screen_rebuilds_the_terminal() {
        let mut t = HostTerm::new(Size { cols: 20, rows: 4 });
        t.advance("저장된 화면\r\nline 2".as_bytes());
        let mut file = b"20 4\n".to_vec();
        file.extend(t.snapshot_with_history(HISTORY));
        let (size, bytes) = parse(&file).unwrap();
        assert_eq!(size, Size { cols: 20, rows: 4 });
        let mut restored = HostTerm::new(size);
        restored.advance(bytes);
        assert_eq!(restored.screen_lines(), t.screen_lines());
        assert!(parse(b"garbage").is_none());
    }

    #[test]
    fn concurrent_saves_never_fail_and_the_newest_screen_wins() {
        let dir = tempfile::tempdir().unwrap();
        let id = uuid::Uuid::new_v4();
        let size = Size { cols: 10, rows: 2 };
        let handles: Vec<_> = (0..16u64)
            .map(|v| {
                let d = dir.path().to_path_buf();
                std::thread::spawn(move || save_in(&d, id, v, size, format!("screen {v}").as_bytes()))
            })
            .collect();
        for h in handles {
            h.join().unwrap().expect("every save succeeds");
        }
        let file = std::fs::read(dir.path().join(format!("{id}.term"))).unwrap();
        assert_eq!(parse(&file).unwrap().1, b"screen 15", "the newest content stays");
        // An older snapshot that finishes late does not replace it.
        save_in(dir.path(), id, 3, size, b"stale").unwrap();
        assert_eq!(parse(&std::fs::read(dir.path().join(format!("{id}.term"))).unwrap()).unwrap().1, b"screen 15");
        let leftovers: Vec<_> = std::fs::read_dir(dir.path()).unwrap().filter_map(|e| e.ok()).collect();
        assert_eq!(leftovers.len(), 1, "no temporary files left behind");
    }
}
