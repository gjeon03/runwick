//! Folders a test keeps past its own scope (projects, repositories, databases). They all sit in
//! one folder per test process in the system temp folder, removed when the process exits. A
//! folder whose process is gone (killed, or still being written to while it exited) is removed
//! when a later run starts.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// Removed when the process exits.
static AT_EXIT: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// A new empty folder that stays until the test process exits.
pub fn dir() -> PathBuf {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    let root = ROOT.get_or_init(|| process_dir(&std::env::temp_dir(), "runwick-test-"));
    tempfile::tempdir_in(root).unwrap().keep()
}

/// This process's empty folder `<prefix><pid>` in `parent`, removed when the process exits.
/// Folders there of processes that are gone go first.
pub fn process_dir(parent: &Path, prefix: &str) -> PathBuf {
    sweep(parent, prefix);
    let dir = parent.join(format!("{prefix}{}", std::process::id()));
    // One left by an earlier process with the same id holds nothing of this run.
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    remove_at_exit(&dir);
    dir
}

fn remove_at_exit(path: &Path) {
    static REGISTERED: OnceLock<()> = OnceLock::new();
    REGISTERED.get_or_init(|| {
        // SAFETY: registers a plain function that only removes folders.
        assert_eq!(unsafe { libc::atexit(remove_all) }, 0);
    });
    AT_EXIT.lock().unwrap().push(path.to_path_buf());
}

extern "C" fn remove_all() {
    // Never wait at exit: if the list is busy, a later run's sweep takes the folders instead.
    let Ok(mut paths) = AT_EXIT.try_lock() else { return };
    for p in std::mem::take(&mut *paths) {
        // A host thread may still be writing in it; a few tries usually win.
        for _ in 0..3 {
            if std::fs::remove_dir_all(&p).is_ok() || !p.exists() {
                break;
            }
        }
    }
}

fn sweep(parent: &Path, prefix: &str) {
    let Ok(entries) = std::fs::read_dir(parent) else { return };
    for e in entries.flatten() {
        let name = e.file_name();
        let pid = name.to_str().and_then(|n| n.strip_prefix(prefix)).and_then(|p| p.parse::<u32>().ok());
        if let Some(pid) = pid
            && pid != std::process::id()
            && !alive(pid)
        {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

fn alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else { return true };
    // SAFETY: signal 0 only asks whether the process exists.
    let found = unsafe { libc::kill(pid, 0) } == 0;
    found || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}
