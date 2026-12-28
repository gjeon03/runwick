//! Runwick's presence on this computer while the window is closed (MenuBar.dc.html).
//!
//! - An open window holds a shared lock on `RUNWICK_HOME/gui.lock`. The menu bar process
//!   (`runwick menubar`) steps aside while any window holds it: the window is the presence.
//! - Closing the window starts `runwick menubar --after-window` when this computer's host may
//!   still run work. The menu bar process itself checks the host, the runs and the
//!   [`MENUBAR_ENABLED_KEY`] preference, and exits when it has nothing to show.
//! - The menu bar opens a window with `--open activity|quit|session:<id>`; the request is applied
//!   once, after the saved layout was restored (which would otherwise replace it).

use crate::App;
use crate::client::HostKey;
use crate::shell::{actions, data, layout};
use crate::state::{Modal, Page, RightPanel, WsKey};
use runwick_core::api::sessions::Phase;
use runwick_core::paths;
use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use uuid::Uuid;

/// Host key/value preference (`kv.get`/`kv.put`, JSON bool): show the menu bar icon after the
/// window closes while runs continue. Missing means on.
pub const MENUBAR_ENABLED_KEY: &str = "menubar.enabled";

pub fn menubar_enabled(value: Option<&serde_json::Value>) -> bool {
    value.and_then(serde_json::Value::as_bool).unwrap_or(true)
}

fn lock_file(home: &Path, name: &str) -> io::Result<File> {
    OpenOptions::new().create(true).truncate(false).write(true).open(home.join(name))
}

fn hold_window_at(home: &Path) -> io::Result<File> {
    std::fs::create_dir_all(home)?;
    // A last window can be awaiting the idle shutdown reply. Register before connecting
    // to the host, after that window finishes closing or cancels its shutdown.
    let gate = lock_file(home, "gui-transition.lock")?;
    gate.lock_shared()?;
    let window = lock_file(home, "gui.lock")?;
    window.lock_shared()?;
    Ok(window)
}

/// A shared presence lock for a window that only needs to announce its lifetime.
pub fn hold_window_lock() -> Option<File> {
    hold_window_at(&paths::home()).ok()
}

pub(crate) struct WindowPresence {
    home: PathBuf,
    window: Option<File>,
    /// Acquired only by a confirmed last window, through shutdown or cancellation.
    closing: Option<File>,
    #[cfg(test)]
    offline: bool,
}

impl WindowPresence {
    pub(crate) fn register() -> Self {
        Self::at(paths::home())
    }

    fn at(home: PathBuf) -> Self {
        let window = hold_window_at(&home).inspect_err(|e| tracing::warn!("window lock unavailable: {e}")).ok();
        Self {
            home,
            window,
            closing: None,
            #[cfg(test)]
            offline: false,
        }
    }

    #[cfg(test)]
    pub(crate) fn offline() -> Self {
        Self { home: PathBuf::new(), window: None, closing: None, offline: true }
    }

    /// Commit an idle quit. A remaining window keeps the host, while the last window
    /// excludes new registrations until the shutdown reply is handled.
    pub(crate) fn begin_idle_quit(&mut self) -> bool {
        #[cfg(test)]
        if self.offline {
            return true;
        }
        if self.closing.is_some() {
            return true;
        }
        self.claim_last().unwrap_or_else(|e| {
            tracing::warn!("could not establish last window: {e}");
            false
        })
    }

    fn claim_last(&mut self) -> io::Result<bool> {
        let Some(window) = &self.window else { return Ok(false) };
        let gate = lock_file(&self.home, "gui-transition.lock")?;
        gate.lock()?;
        window.unlock()?;
        match window.try_lock() {
            Ok(()) => {
                // Retain shared presence even if a later host reply keeps this window open.
                window.unlock()?;
                window.lock_shared()?;
                self.closing = Some(gate);
                Ok(true)
            }
            Err(TryLockError::WouldBlock) => {
                // This window is committed to closing. Its peer can now claim the last quit.
                self.window.take();
                Ok(false)
            }
            Err(TryLockError::Error(e)) => {
                window.lock_shared()?;
                Err(e)
            }
        }
    }

    pub(crate) fn cancel_idle_quit(&mut self) {
        self.closing.take();
    }
}

/// Whether a Runwick window for this `RUNWICK_HOME` is open right now.
pub fn window_open() -> bool {
    window_open_at(&paths::home())
}

fn window_open_at(home: &Path) -> bool {
    let Ok(file) = OpenOptions::new().write(true).open(home.join("gui.lock")) else {
        return false;
    };
    // Do not take the menu's exclusive probe between a window releasing its shared
    // lock and checking for peers. During that transition a window is present.
    let gate = lock_file(home, "gui-transition.lock").ok();
    if gate.as_ref().is_some_and(|g| matches!(g.try_lock_shared(), Err(TryLockError::WouldBlock))) {
        return true;
    }
    match file.try_lock() {
        Ok(()) => {
            let _ = file.unlock();
            false
        }
        Err(TryLockError::WouldBlock) => true,
        Err(TryLockError::Error(_)) => false,
    }
}

/// What the window shows first when the menu bar opens it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenRequest {
    /// The 전체 활동 panel.
    Activity,
    /// The 작업까지 종료 dialog.
    Quit,
    Settings,
    /// One session's terminal tab.
    Session(Uuid),
}

impl OpenRequest {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "activity" => Some(Self::Activity),
            "quit" => Some(Self::Quit),
            "settings" => Some(Self::Settings),
            _ => s.strip_prefix("session:").and_then(|id| id.parse().ok()).map(Self::Session),
        }
    }

    /// The `--open` value that [`OpenRequest::parse`] reads back.
    pub fn to_arg(self) -> String {
        match self {
            Self::Activity => "activity".into(),
            Self::Quit => "quit".into(),
            Self::Settings => "settings".into(),
            Self::Session(id) => format!("session:{id}"),
        }
    }
}

static OPEN_REQUEST: Mutex<Option<OpenRequest>> = Mutex::new(None);

/// Remember a request from the command line; [`apply_open_request`] shows it once.
pub fn request_open(req: OpenRequest) {
    if let Ok(mut slot) = OPEN_REQUEST.lock() {
        *slot = Some(req);
    }
}

/// Every frame until done: apply the pending request once the layout is restored.
pub fn apply_open_request(app: &mut App) {
    let Some(req) = OPEN_REQUEST.lock().ok().and_then(|slot| *slot) else {
        return;
    };
    if !layout::is_restored(app) {
        return;
    }
    match req {
        OpenRequest::Activity => {
            app.ui.page = Page::Work;
            app.ui.show_panel_root(RightPanel::Activity, None);
        }
        OpenRequest::Quit => app.ui.modal = Some(Modal::Quit),
        OpenRequest::Settings => actions::open_settings(app, None),
        OpenRequest::Session(id) => {
            let Some(list) = data::all_sessions(app, HostKey::Local).data else {
                return;
            };
            match list.iter().find(|s| s.session.id == id).map(|s| s.session.clone()) {
                Some(s) => {
                    let ws = WsKey { host: HostKey::Local, id: s.workspace_id };
                    if s.parent_id.is_some() {
                        actions::select_workspace(app, s.project_id, ws);
                        crate::views::collab::open_worker(app, HostKey::Local, id);
                    } else {
                        actions::open_session(app, s.project_id, ws, id, s.hidden);
                    }
                }
                None => app.toast_info("메뉴 막대에서 고른 세션을 찾지 못했어요"),
            }
        }
    }
    if let Ok(mut slot) = OPEN_REQUEST.lock() {
        *slot = None;
    }
}

/// The window is closing. Keep a presence in the menu bar when this computer's host is still up
/// and a session process is alive (unknown counts as alive); the menu bar process decides the rest.
pub fn on_window_closed(app: &mut App) {
    if !cfg!(target_os = "macos") || verification_run() {
        return;
    }
    // Also false after "작업까지 종료", which stops the host and disconnects.
    if !app.hub.state(HostKey::Local).is_connected() {
        return;
    }
    // Quiet sessions (입력 대기) count: their processes keep running without the window.
    if let Some(list) = data::all_sessions(app, HostKey::Local).data {
        let alive = list.iter().any(|s| {
            data::live_of(app, HostKey::Local, s).is_some_and(|l| matches!(l.phase, Phase::Running | Phase::Starting))
        });
        if !alive {
            return;
        }
    }
    if let Err(e) = spawn_menubar(&app.exe) {
        tracing::warn!("menu bar presence not started: {e}");
    }
}

/// Snapshot and scripted-input runs verify the window; they never leave a menu bar behind.
fn verification_run() -> bool {
    crate::snapshot::requested() || crate::terminal::verify::requested()
}

fn spawn_menubar(exe: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(paths::logs_dir())?;
    let log = OpenOptions::new().create(true).append(true).open(paths::logs_dir().join("menubar.log"))?;
    Command::new(exe)
        .args(["menubar", "--after-window"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(log))
        .process_group(0)
        .spawn()
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A program another test starts right now holds a copy of the lock until it has started.
    fn closed_soon(home: &std::path::Path) -> bool {
        (0..200).any(|_| {
            let closed = !window_open_at(home);
            if !closed {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            closed
        })
    }

    #[test]
    fn simultaneous_idle_quits_leave_one_window_responsible_for_shutdown() {
        use std::sync::{Arc, Barrier};

        let home = std::env::temp_dir().join(format!("runwick-window-{}", Uuid::new_v4()));
        let a = WindowPresence::at(home.clone());
        let b = WindowPresence::at(home.clone());
        assert!(window_open_at(&home));
        let ready = Arc::new(Barrier::new(2));
        let handles = [a, b].map(|mut window| {
            let ready = ready.clone();
            std::thread::spawn(move || {
                ready.wait();
                let last = window.begin_idle_quit();
                (last, window)
            })
        });
        let windows = handles.map(|handle| handle.join().unwrap());
        assert_eq!(windows.iter().filter(|(last, _)| *last).count(), 1);
        assert!(window_open_at(&home));
        drop(windows);
        assert!(closed_soon(&home));
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn a_cancelled_last_quit_keeps_presence_and_allows_a_new_window() {
        let home = std::env::temp_dir().join(format!("runwick-window-{}", Uuid::new_v4()));
        let mut a = WindowPresence::at(home.clone());
        assert!(a.begin_idle_quit());
        assert!(a.begin_idle_quit());
        assert!(window_open_at(&home));
        let gate = lock_file(&home, "gui-transition.lock").unwrap();
        assert!(matches!(gate.try_lock_shared(), Err(TryLockError::WouldBlock)));
        a.cancel_idle_quit();
        assert!(window_open_at(&home));
        let mut b = WindowPresence::at(home.clone());
        assert!(!a.begin_idle_quit());
        assert!(b.begin_idle_quit());
        drop(b);
        // The first window can still be finishing its UI teardown.
        assert!(closed_soon(&home));
        drop(a);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn open_requests_round_trip_and_reject_unknown_values() {
        let id = Uuid::new_v4();
        for req in [OpenRequest::Activity, OpenRequest::Quit, OpenRequest::Settings, OpenRequest::Session(id)] {
            assert_eq!(OpenRequest::parse(&req.to_arg()), Some(req));
        }
        assert_eq!(OpenRequest::parse("session:nope"), None);
        assert_eq!(OpenRequest::parse("setting"), None);
    }

    #[test]
    fn menubar_preference_defaults_to_on() {
        assert!(menubar_enabled(None));
        assert!(menubar_enabled(Some(&serde_json::json!("x"))));
        assert!(!menubar_enabled(Some(&serde_json::json!(false))));
        assert!(menubar_enabled(Some(&serde_json::json!(true))));
    }
}
