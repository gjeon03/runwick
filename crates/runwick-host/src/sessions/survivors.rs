//! A previous host's surviving processes are evidence for refusing a second launch.
//! They have no PTY or token on this host and are never signalled here.
use super::pty::{self, Proc};
use crate::host::Host;
use crate::store::db_err;
use runwick_core::api::sessions::{SessionId, SurvivingRun};
use runwick_core::paths::{ENV_HOME, ENV_SESSION_ID};
use runwick_core::rpc::{RpcError, codes, topic};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{HashMap, HashSet};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// A backup, a copied home, and a new OS boot must not inherit PID ownership.
fn scope(c: &Connection) -> Option<String> {
    static BOOT: OnceLock<Option<Uuid>> = OnceLock::new();
    let boot = BOOT
        .get_or_init(|| {
            #[cfg(target_os = "macos")]
            let text = {
                let out = std::process::Command::new("/usr/sbin/sysctl")
                    .args(["-n", "kern.bootsessionuuid"])
                    .output()
                    .ok()?;
                String::from_utf8(out.stdout).ok()?
            };
            #[cfg(not(target_os = "macos"))]
            let text = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
            Uuid::parse_str(text.trim()).ok()
        })
        .as_ref()?;
    let db = std::fs::metadata(c.path()?).ok()?;
    Some(format!("{boot}/{}/{}", db.dev(), db.ino()))
}

pub(super) fn record(c: &Connection, id: SessionId, instance: Uuid, pid: u32) -> rusqlite::Result<()> {
    // The caller still owns the unreaped child. An already-exited program needs no PID guard.
    let birth = pty::proc(pid).map(|p| p.start).unwrap_or(0);
    c.execute(
        "INSERT OR REPLACE INTO session_processes(session_id,instance,scope,pid,birth) VALUES(?1,?2,?3,?4,?5)",
        params![id, instance, scope(c).unwrap_or_default(), pid, birth as i64],
    )?;
    Ok(())
}

pub(super) fn recorded(c: &Connection, id: SessionId) -> rusqlite::Result<Option<Proc>> {
    let row: Option<(String, Proc)> = c
        .query_row("SELECT scope,pid,birth FROM session_processes WHERE session_id=?1", [id], |r| {
            Ok((r.get(0)?, Proc { pid: r.get(1)?, start: r.get::<_, i64>(2)? as u64 }))
        })
        .optional()?;
    Ok(row.and_then(|(saved, p)| (Some(saved) == scope(c) && pty::alive(&p)).then_some(p)))
}

fn describe(p: Proc) -> SurvivingRun {
    SurvivingRun { pid: p.pid, name: super::live::visible(&pty::name(p.pid)) }
}

fn busy(p: Proc) -> RpcError {
    let run = describe(p);
    RpcError::new(
        codes::BUSY,
        format!(
            "이전 실행의 {} (PID {})가 아직 실행 중이에요. 해당 프로세스를 종료한 뒤 다시 시도해 주세요.",
            run.name, run.pid
        ),
    )
}

#[derive(Default)]
pub(super) struct Observed {
    processes: HashMap<SessionId, Vec<Proc>>,
    next_check: Option<Instant>,
    home: Option<PathBuf>,
    changed: bool,
}

impl Observed {
    pub(super) fn ids(&self) -> impl Iterator<Item = SessionId> + '_ {
        self.processes.keys().copied()
    }

    pub(super) fn first(&mut self) -> Option<SurvivingRun> {
        let ids: Vec<_> = self.ids().collect();
        ids.into_iter().find_map(|id| self.get(id))
    }

    /// A finished PTY may still have detached children. Check the known process identities
    /// and discover marked descendants from all runs on this host in a single process scan.
    pub(super) fn after_runs(
        &mut self,
        ids: &HashSet<SessionId>,
        known: Vec<(SessionId, Proc)>,
    ) -> Option<SurvivingRun> {
        if let Some(found) = self.first() {
            return Some(found);
        }
        for (id, p) in known {
            if pty::alive(&p) {
                self.processes.entry(id).or_default().push(p);
            }
        }
        if !ids.is_empty() && self.home.is_some() {
            discover(self.home.as_deref(), ids, &HashMap::new(), &mut self.processes);
        }
        self.changed |= !self.processes.is_empty();
        self.first()
    }

    fn current(&mut self, id: SessionId) -> Option<Proc> {
        loop {
            let ps = self.processes.get(&id)?;
            if let Some(p) = ps.iter().copied().find(pty::alive) {
                return Some(p);
            }
            // A lookup or restart may beat the background poll to the last known process's exit.
            // Keep the observation locked until the late children have been checked.
            self.recheck([id]);
        }
    }

    pub(super) fn get(&mut self, id: SessionId) -> Option<SurvivingRun> {
        self.current(id).map(describe)
    }

    fn recheck(&mut self, ids: impl IntoIterator<Item = SessionId>) {
        let mut missing = HashSet::new();
        for id in ids {
            let Some(ps) = self.processes.get_mut(&id) else { continue };
            let before = ps.len();
            ps.retain(pty::alive);
            self.changed |= before != ps.len();
            if ps.is_empty() {
                missing.insert(id);
            }
        }
        if !missing.is_empty() {
            // Only these sessions lost their last known member. A child started since our
            // previous scan may have detached (setsid) and been reparented before this check.
            discover(self.home.as_deref(), &missing, &HashMap::new(), &mut self.processes);
            self.processes.retain(|_, ps| !ps.is_empty());
        }
    }

    pub(super) fn poll(&mut self, now: Instant) -> (bool, Option<Instant>) {
        if !self.processes.is_empty() && self.next_check.is_none_or(|t| t <= now) {
            self.recheck(self.ids().collect::<Vec<_>>());
            self.next_check = Some(now + Duration::from_secs(1));
        }
        if self.processes.is_empty() {
            self.next_check = None;
        }
        (std::mem::take(&mut self.changed), self.next_check)
    }
}

pub(super) fn reject(host: &Host, id: SessionId) -> Result<(), RpcError> {
    // An explicitly managed run still follows its existing stop/refresh policy.
    if host.sessions.get(id).is_some_and(|rt| rt.lock().run_active()) {
        return Ok(());
    }
    let cached = host.sessions.survivors.lock().unwrap().current(id);
    if let Some(p) = cached {
        return Err(busy(p));
    }
    // A second socket on the same database may have committed a run since this host booted.
    if let Some(p) = host.store.with(|c| recorded(c, id)).map_err(db_err)? {
        host.sessions.survivors.lock().unwrap().processes.insert(id, vec![p]);
        host.sessions.wake();
        host.bus.changed(&[topic::SESSIONS]);
        return Err(busy(p));
    }
    Ok(())
}

/// One scan at host startup. For older rows without a receipt, require both launch markers.
/// For a confirmed leader, include its terminal jobs even when macOS hides their environment.
pub(super) fn recover(host: &Host) -> rusqlite::Result<()> {
    let (mut found, candidates, home) = host.store.with(|c| {
        let scope = scope(c);
        let mut st = c.prepare(
            "SELECT s.id,p.scope,p.pid,p.birth FROM sessions s
            LEFT JOIN session_processes p ON p.session_id=s.id WHERE s.was_running=1 AND s.origin_host IS NULL",
        )?;
        let mut found = HashMap::new();
        let mut candidates = HashSet::new();
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            let id = r.get(0)?;
            match r.get::<_, Option<String>>(1)? {
                Some(saved) if scope.as_ref() == Some(&saved) => {
                    let p = Proc { pid: r.get(2)?, start: r.get::<_, i64>(3)? as u64 };
                    if pty::alive(&p) {
                        found.insert(id, vec![p]);
                    }
                }
                Some(_) => continue,
                None => {}
            }
            candidates.insert(id);
        }
        let home = c.path().and_then(|path| Path::new(path).parent()?.canonicalize().ok());
        Ok((found, candidates, home))
    })?;
    if !candidates.is_empty() {
        let leaders: HashMap<_, _> = found.iter().map(|(id, ps)| (ps[0].pid, (*id, ps[0]))).collect();
        discover(home.as_deref(), &candidates, &leaders, &mut found);
    }
    let mut observed = host.sessions.survivors.lock().unwrap();
    observed.home = home;
    observed.processes = found;
    Ok(())
}

fn discover(
    home: Option<&Path>,
    candidates: &HashSet<SessionId>,
    leaders: &HashMap<u32, (SessionId, Proc)>,
    found: &mut HashMap<SessionId, Vec<Proc>>,
) {
    for pid in pty::all_pids() {
        let Some(p) = pty::proc(pid) else { continue };
        let id = if leaders.is_empty() {
            None
        } else {
            let sid = unsafe { libc::getsid(pid as libc::pid_t) };
            leaders.get(&(sid as u32)).and_then(|(id, leader)| pty::alive(leader).then_some(*id))
        };
        if let Some(id) = id.or_else(|| marked_session(pid, home, candidates))
            && pty::alive(&p)
        {
            let ps = found.entry(id).or_default();
            if !ps.contains(&p) {
                ps.push(p);
            }
        }
    }
}

fn marked_session(pid: u32, home: Option<&Path>, candidates: &HashSet<SessionId>) -> Option<SessionId> {
    let (_, env) = crate::gui_token::proc::cmdline(pid)?;
    let value = |key: &str| env.iter().find_map(|e| e.split_once('=').filter(|(k, _)| *k == key).map(|(_, v)| v));
    let id = Uuid::parse_str(value(ENV_SESSION_ID)?).ok()?;
    (candidates.contains(&id) && Path::new(value(ENV_HOME)?).canonicalize().ok()?.as_path() == home?).then_some(id)
}

pub(super) fn reject_recorded(c: &Connection, id: SessionId) -> rusqlite::Result<Option<RpcError>> {
    Ok(recorded(c, id)?.map(busy))
}
