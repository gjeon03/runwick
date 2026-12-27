//! Bringing a device to this app's Runwick version. The app and a device's host must be the same
//! version, and a device may have no window to update from (Linux), so the app does it: it asks
//! the host there what is running, copies the new Runwick, and has the old host stop so that the
//! next connection starts the new one. Nothing changes on the device before the person agreed to
//! stop what runs there, and a device with a newer Runwick is never taken back.

use super::probe::{self, Source};
use super::ssh::Route;
use crate::App;
use crate::client::HostKey;
use runwick_core::api::devices::{DeviceId, DeviceUpdate, DevicesUpdate};
use runwick_core::api::host::{
    Hello, HostHello, HostRestartForUpdate, HostShutdown, HostWindowStatus, ShutdownParams, ShutdownReport,
    WindowStatus,
};
use runwick_core::api::sessions::{Phase, SessionInfo, SessionQuery, SessionsList};
use runwick_core::rpc::{Message, Method, ResBody, RpcError};
use runwick_core::wire::{Decoder, Frame};
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// An update as the person sees it.
#[derive(Debug, Clone, PartialEq)]
pub enum Update {
    Working,
    /// These runs would stop: waiting for the person.
    Ask(Vec<String>),
    Failed(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// Runs that would stop; nothing was changed.
    Running(Vec<String>),
    Done {
        /// Where the Runwick of this version is.
        exe: String,
        /// Runs with processes that did not end.
        left: usize,
    },
}

/// Whether `theirs` is an older version than `ours`. Unreadable versions are not.
pub fn older(theirs: &str, ours: &str) -> bool {
    let parts = |v: &str| v.split('.').map(|p| p.parse::<u64>().ok()).collect::<Option<Vec<_>>>();
    matches!((parts(theirs), parts(ours)), (Some(t), Some(o)) if t < o)
}

pub fn state(app: &App, id: DeviceId) -> Option<Update> {
    app.feat.devices.remote.updates.get(&id).cloned()
}

pub fn dismiss(app: &mut App, id: DeviceId) {
    app.feat.devices.remote.updates.remove(&id);
}

/// Update in the background; `then` runs in the window once the device has this version.
pub fn start(
    app: &mut App,
    ctx: &egui::Context,
    id: DeviceId,
    route: Route,
    stop: bool,
    then: impl FnOnce(&mut App, String) + Send + 'static,
) {
    if state(app, id) == Some(Update::Working) {
        return;
    }
    app.feat.devices.remote.updates.insert(id, Update::Working);
    let own = app.exe.clone();
    crate::views::devices::background(
        app,
        ctx,
        move || run(&route, &own, stop),
        move |app, out| {
            let updates = &mut app.feat.devices.remote.updates;
            match out {
                Ok(Outcome::Running(runs)) => {
                    updates.insert(id, Update::Ask(runs));
                }
                Ok(Outcome::Done { exe, left }) => {
                    updates.remove(&id);
                    if left > 0 {
                        app.toast_error(&format!(
                            "실행 {left}개를 다 멈추지 못했어요. 남은 프로세스는 그 기기에서 종료해 주세요."
                        ));
                    }
                    then(app, exe);
                }
                Err(e) => {
                    updates.insert(id, Update::Failed(e));
                }
            }
        },
    );
}

/// [`start`] for a registered device: connects again afterwards.
pub fn start_registered(app: &mut App, ctx: &egui::Context, id: DeviceId, stop: bool) {
    let Some(d) = super::device(app, id) else { return };
    let route = match Route::for_device(&d, &app.exe) {
        Ok(r) => r,
        Err(e) => return app.toast_error(&e),
    };
    let before = d.remote_exe.clone();
    start(app, ctx, id, route, stop, move |app, exe| {
        if before.as_ref() == Some(&exe) {
            return super::reconnect(app, id);
        }
        let p = DeviceUpdate { id, name: None, remote_exe: Some(exe.clone()) };
        app.hub.call::<DevicesUpdate>(HostKey::Local, p, move |app, res| match res {
            Ok(_) => {
                if let Some(mut d) = super::device(app, id) {
                    d.remote_exe = Some(exe);
                    super::connect(app, &d);
                }
            }
            Err(e) => app.toast_error(&format!("기기 정보를 바꾸지 못했어요: {}", e.message)),
        });
    });
}

/// `stop`: the person agreed to stop what runs there.
pub fn run(route: &Route, own_exe: &Path, stop: bool) -> Result<Outcome, String> {
    let ours = runwick_core::VERSION;
    let Route::Ssh { target, port, exe } = route else {
        return Err("시뮬레이션 기기는 이 앱의 Runwick으로 실행돼요".into());
    };
    let said = |f: super::ssh::Failure| f.explain(target);
    let platform = probe::login(target, *port, false).map_err(said)?;
    let source = Source::find(&platform, own_exe).ok_or_else(|| {
        format!("이 앱에는 {}용 Runwick이 없어요. 그 기기에서 직접 업데이트해 주세요.", platform.label())
    })?;

    let mut old = Peer::open(route)?;
    let running = match old.version == ours {
        true => return Ok(Outcome::Done { exe: exe.clone(), left: 0 }),
        false if !older(&old.version, ours) => return Err(newer_there(&old.version)),
        false => old.running()?,
    };
    drop(old);
    if !stop && !running.is_empty() {
        return Ok(Outcome::Running(running));
    }

    let new = probe::install(target, *port, &source).map_err(said)?;
    if new.version != ours {
        return Err(format!("복사했지만 {} 버전이 실행돼요 ({})", new.version, new.path));
    }
    let new_route = Route::Ssh { target: target.clone(), port: *port, exe: new.path.clone() };
    let mut peer = Peer::open(&new_route)?;
    if peer.version == ours {
        return Ok(Outcome::Done { exe: new.path, left: 0 });
    }
    // Something may have started since the first look.
    let running = peer.running()?;
    if !stop && !running.is_empty() {
        return Ok(Outcome::Running(running));
    }
    let report = peer.stop_host().map_err(|e| format!("이전 Runwick을 멈추지 못했어요: {}", e.message))?;
    Ok(Outcome::Done { exe: new.path, left: report.leftovers.len() })
}

pub fn newer_there(version: &str) -> String {
    format!("그 기기의 Runwick {version}이 더 새 버전이에요. 이 컴퓨터의 Runwick을 업데이트해 주세요.")
}

/// Titles of the sessions with a live process.
fn running_titles(list: &[SessionInfo]) -> Vec<String> {
    list.iter()
        .filter(|s| s.live.as_ref().is_some_and(|l| matches!(l.phase, Phase::Starting | Phase::Running)))
        .map(|s| s.session.title.clone())
        .collect()
}

/// A short connection to a device's host of any version, apart from the window's own.
struct Peer {
    child: Child,
    to: ChildStdin,
    from: mpsc::Receiver<Frame>,
    next: u64,
    version: String,
}

impl Peer {
    fn open(route: &Route) -> Result<Peer, String> {
        let failed = |e: std::io::Error| format!("ssh를 실행하지 못했어요: {e}");
        let mut child = route
            .host_command()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(failed)?;
        let (Some(to), Some(mut out)) = (child.stdin.take(), child.stdout.take()) else {
            return Err("ssh에 연결하지 못했어요".into());
        };
        let (tx, from) = mpsc::channel();
        std::thread::spawn(move || {
            let (mut dec, mut buf) = (Decoder::new(), vec![0u8; 65536]);
            while let Ok(n @ 1..) = out.read(&mut buf) {
                dec.push(&buf[..n]);
                while let Ok(Some(f)) = dec.next_frame() {
                    if tx.send(f).is_err() {
                        return;
                    }
                }
            }
        });
        let mut p = Peer { child, to, from, next: 1, version: String::new() };
        let hello = Hello {
            client: format!("Runwick {} · update", runwick_core::VERSION),
            version: runwick_core::VERSION.into(),
            interactive: true,
            token: None,
        };
        // Only the version is needed: other fields may differ between versions.
        let info = p.request(HostHello::NAME, serde_json::to_value(hello).unwrap_or_default());
        let info = info.map_err(|e| format!("그 기기의 Runwick이 답하지 않아요: {}", e.message))?;
        p.version = info["version"].as_str().unwrap_or_default().to_string();
        Ok(p)
    }

    fn running(&mut self) -> Result<Vec<String>, String> {
        let failed = |e: RpcError| format!("그 기기에서 실행 중인 작업을 확인하지 못했어요: {}", e.message);
        let s: WindowStatus = self.call::<HostWindowStatus>(()).map_err(failed)?;
        if s.may_restart {
            return Ok(s.running.into_iter().map(|r| r.title).collect());
        }
        let q = SessionQuery { include_hidden: true, include_archived: true, ..Default::default() };
        Ok(running_titles(&self.call::<SessionsList>(q).map_err(failed)?))
    }

    /// Stop its runs and the host itself. A Runwick replaced at the same path still counts as the
    /// host's own window; one at another path may only ask for the restart.
    fn stop_host(&mut self) -> Result<ShutdownReport, RpcError> {
        if self.call::<HostWindowStatus>(())?.window {
            self.call::<HostShutdown>(ShutdownParams { stop_runs: true })
        } else {
            self.call::<HostRestartForUpdate>(())
        }
    }

    fn call<M: Method>(&mut self, params: M::Params) -> Result<M::Output, RpcError> {
        let params = serde_json::to_value(params).map_err(RpcError::internal)?;
        serde_json::from_value(self.request(M::NAME, params)?).map_err(RpcError::internal)
    }

    fn request(&mut self, method: &str, params: serde_json::Value) -> Result<serde_json::Value, RpcError> {
        let id = self.next;
        self.next += 1;
        let req = Frame::Message(Message::Req { id, method: method.into(), params });
        let bytes = req.encode().map_err(RpcError::internal)?;
        self.to.write_all(&bytes).and_then(|()| self.to.flush()).map_err(RpcError::internal)?;
        // Stopping runs waits for their processes to end.
        let end = Instant::now() + Duration::from_secs(60);
        loop {
            match self.from.recv_timeout(end.saturating_duration_since(Instant::now())) {
                Ok(Frame::Message(Message::Res { id: i, body })) if i == id => {
                    return match body {
                        ResBody::Ok(v) => Ok(v),
                        ResBody::Err(e) => Err(e),
                    };
                }
                Ok(_) => {}
                Err(mpsc::RecvTimeoutError::Timeout) => return Err(RpcError::internal("시간 초과")),
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(RpcError::internal("연결이 끊겼어요")),
            }
        }
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_older_device_is_updated() {
        assert!(older("0.2.3", "0.2.4"));
        assert!(older("0.2.9", "0.2.10"), "numbers, not text");
        assert!(!older("0.2.4", "0.2.4"));
        assert!(!older("0.3.0", "0.2.4"));
        assert!(!older("", "0.2.4") && !older("dev", "0.2.4"));
    }

    /// By hand, on a device whose `~/.runwick/bin/runwick` is an older version:
    /// `RW_DEVICE=mini RW_APP=dist/Runwick.app cargo test -p runwick-app an_older_device -- --ignored --nocapture`
    #[test]
    #[ignore = "updates Runwick on a device and stops its runs (RW_DEVICE, RW_APP)"]
    fn an_older_device_gets_this_version() {
        let target = std::env::var("RW_DEVICE").expect("RW_DEVICE");
        let own = Path::new(&std::env::var("RW_APP").expect("RW_APP")).join("Contents/MacOS/runwick");
        let exe = probe::find_runwick(&target, None).unwrap().expect("a Runwick there").path;
        let route = Route::Ssh { target, port: None, exe };
        println!("before: {}", Peer::open(&route).unwrap().version);
        let first = run(&route, &own, false).unwrap();
        println!("without stopping: {first:?}");
        if matches!(first, Outcome::Running(_)) {
            assert_ne!(Peer::open(&route).unwrap().version, runwick_core::VERSION, "nothing changed yet");
        }
        let began = Instant::now();
        println!("{:?} in {:?}", run(&route, &own, true).unwrap(), began.elapsed());
        assert_eq!(Peer::open(&route).unwrap().version, runwick_core::VERSION);
    }
}
