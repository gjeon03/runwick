//! Resolve a new standalone Codex conversation from the rollout its own writer has open.
//! The cwd and the age of a file cannot identify a run when several CLIs share a folder.

use super::pty::{self, Proc};
use std::ffi::{OsStr, OsString};
use std::io::{BufRead, BufReader, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;
use uuid::Uuid;

pub fn sessions_dir(env: &[(String, String)], cwd: &Path) -> PathBuf {
    let get = |key| env.iter().find(|(k, v)| k == key && !v.is_empty()).map(|(_, v)| PathBuf::from(v));
    let home =
        get("CODEX_HOME").unwrap_or_else(|| get("HOME").unwrap_or_else(runwick_core::paths::user_home).join(".codex"));
    cwd.join(home).join("sessions")
}

pub struct Writer {
    pub leader: Proc,
    npm_args: Option<Vec<OsString>>,
    child: Option<Proc>,
}

impl Writer {
    pub fn new(leader: Proc, executable: &Path, args: &[OsString]) -> Self {
        // The official npm launcher runs Node and spawns one native executable with the
        // same argv. Other launchers can still own the file themselves.
        let npm = executable.canonicalize().is_ok_and(|p| p.ends_with("@openai/codex/bin/codex.js"));
        Self { leader, npm_args: npm.then(|| args.to_vec()), child: None }
    }

    fn process(&mut self) -> Option<Proc> {
        let Some(args) = &self.npm_args else { return Some(self.leader) };
        // A shebang may still be in /usr/bin/env when spawned. Recent Node launchers
        // can exec the native binary in place; older versions spawn it as a child.
        match crate::gui_token::proc::name(self.leader.pid).as_deref() {
            Some("codex") => return Some(self.leader),
            Some("node") => (),
            _ => return None,
        }
        if let Some(child) = self.child {
            return (pty::alive(&child) && crate::collab::parent_pid(child.pid) == Some(self.leader.pid))
                .then_some(child);
        }
        let mut children = launcher_children(self.leader.pid)?.into_iter().filter(|child| {
            crate::collab::parent_pid(child.pid) == Some(self.leader.pid)
                && crate::gui_token::proc::name(child.pid).as_deref() == Some("codex")
                && crate::gui_token::proc::cmdline(child.pid).is_some_and(|(argv, _)| {
                    argv.iter().skip(1).map(OsStr::new).eq(args.iter().map(OsString::as_os_str))
                })
        });
        let child = children.next()?;
        if children.next().is_some() {
            return None;
        }
        self.child = Some(child);
        Some(child)
    }

    pub fn thread(&mut self, root: &Path, cwd: &Path) -> Option<(Proc, Uuid)> {
        let writer = self.process()?;
        let root = root.canonicalize().ok()?;
        let mut found = None;
        for file in writable_files(writer.pid)? {
            if !file.path.starts_with(&root) {
                continue;
            }
            let Some(name) = file.path.file_name().and_then(OsStr::to_str) else { continue };
            if !name.starts_with("rollout-") || !name.ends_with(".jsonl") {
                continue;
            }
            match primary_thread(&file, cwd)? {
                None => continue,
                Some(id) if found.is_none() || found == Some(id) => found = Some(id),
                Some(_) => return None,
            }
        }
        found.filter(|_| pty::alive(&writer)).map(|id| (writer, id))
    }
}

#[cfg(target_os = "macos")]
fn launcher_children(pid: u32) -> Option<Vec<Proc>> {
    // libproc returns a count of direct children. A full buffer is ambiguous.
    let mut pids = [0i32; 16];
    // SAFETY: pids spans exactly the supplied buffer size.
    let count =
        unsafe { libc::proc_listchildpids(pid as i32, pids.as_mut_ptr().cast(), std::mem::size_of_val(&pids) as i32) };
    let count = usize::try_from(count).ok()?;
    (count < pids.len()).then(|| pids[..count].iter().filter_map(|pid| pty::proc(*pid as u32)).collect())
}

#[cfg(not(target_os = "macos"))]
fn launcher_children(pid: u32) -> Option<Vec<Proc>> {
    Some(pty::descendants(&[pid]))
}

struct WritableFile {
    path: PathBuf,
    dev: u64,
    ino: u64,
}

/// Outer None means ambiguous/incomplete evidence. An explicitly non-interactive or child
/// rollout can be ignored even when the main Codex process has it open too.
fn primary_thread(open: &WritableFile, cwd: &Path) -> Option<Option<Uuid>> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&open.path)
        .ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || (metadata.dev(), metadata.ino()) != (open.dev, open.ino) {
        return None;
    }
    let mut line = String::new();
    BufReader::new(file.take(4 * 1024 * 1024)).read_line(&mut line).ok()?;
    if !line.ends_with('\n') {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(&line).ok()?;
    if v.get("type")?.as_str()? != "session_meta" {
        return None;
    }
    let p = v.get("payload")?;
    let thread_id = p.get("id")?.as_str()?;
    if p.get("parent_thread_id").is_some_and(|parent| !parent.is_null())
        || p.get("session_id").and_then(|id| id.as_str()).is_some_and(|root| root != thread_id)
        || p.get("thread_source").and_then(|source| source.as_str()).is_some_and(|source| source != "user")
    {
        return Some(None);
    }
    let source = p.get("source")?;
    if source.get("subagent").is_some() || matches!(source.as_str(), Some("exec" | "subagent")) {
        return Some(None);
    }
    if !matches!(source.as_str(), Some("cli" | "vscode")) {
        return None;
    }
    let dir = Path::new(p.get("cwd")?.as_str()?);
    if dir != cwd && dir.canonicalize().ok()? != cwd.canonicalize().ok()? {
        return None;
    }
    let id = Uuid::parse_str(thread_id).ok()?;
    open.path.file_name()?.to_str()?.ends_with(&format!("-{id}.jsonl")).then_some(Some(id))
}

/// Files `pid` has open for writing; `None` when that could not be read. One without a file any
/// more is left out: Codex's server keeps the terminal it was started from, also a closed one.
pub fn open_for_writing(pid: u32) -> Option<Vec<PathBuf>> {
    list_writable(pid, true).map(|files| files.into_iter().map(|f| f.path).collect())
}

/// `None` unless every file could be read.
fn writable_files(pid: u32) -> Option<Vec<WritableFile>> {
    list_writable(pid, false)
}

#[cfg(target_os = "macos")]
fn list_writable(pid: u32, skip_unreadable: bool) -> Option<Vec<WritableFile>> {
    use std::mem::{size_of, size_of_val};
    use std::os::unix::ffi::OsStrExt;

    // Darwin sys/proc_info.h: vnode_fdinfowithpath wraps proc_fileinfo and vnode_info_path.
    // libc exposes the latter and the syscall, but not this flavour's wrapper.
    #[repr(C)]
    struct VnodeFdInfoWithPath {
        open_flags: u32,
        status: u32,
        offset: libc::off_t,
        file_type: i32,
        guard_flags: u32,
        vnode: libc::vnode_info_path,
    }
    const PROC_PIDFDVNODEPATHINFO: i32 = 2;
    const FWRITE: u32 = 2;
    // SAFETY: null buffer requests the size of this pid's descriptor list.
    let bytes = unsafe { libc::proc_pidinfo(pid as i32, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
    if bytes <= 0 {
        return None;
    }
    let mut fds =
        vec![libc::proc_fdinfo { proc_fd: -1, proc_fdtype: 0 }; bytes as usize / size_of::<libc::proc_fdinfo>() + 16];
    let capacity = i32::try_from(size_of_val(fds.as_slice())).ok()?;
    // SAFETY: the initialized descriptor array spans exactly capacity bytes.
    let got = unsafe { libc::proc_pidinfo(pid as i32, libc::PROC_PIDLISTFDS, 0, fds.as_mut_ptr().cast(), capacity) };
    if got <= 0 || got >= capacity {
        return None;
    }
    fds.truncate(got as usize / size_of::<libc::proc_fdinfo>());
    let mut files = Vec::new();
    for fd in fds.iter().filter(|fd| fd.proc_fdtype == libc::PROX_FDTYPE_VNODE as u32) {
        // SAFETY: the C layout consists only of integers and fixed-size integer arrays.
        let mut info: VnodeFdInfoWithPath = unsafe { std::mem::zeroed() };
        let size = size_of_val(&info) as i32;
        let got = unsafe {
            libc::proc_pidfdinfo(
                pid as i32,
                fd.proc_fd,
                PROC_PIDFDVNODEPATHINFO,
                (&mut info as *mut VnodeFdInfoWithPath).cast(),
                size,
            )
        };
        if got != size {
            if skip_unreadable {
                continue;
            }
            return None;
        }
        if info.open_flags & FWRITE == 0 {
            continue;
        }
        let path = info.vnode.vip_path.as_flattened();
        let end = path.iter().position(|ch| *ch == 0)?;
        let bytes: Vec<_> = path[..end].iter().map(|c| *c as u8).collect();
        let stat = info.vnode.vip_vi.vi_stat;
        files.push(WritableFile {
            path: PathBuf::from(OsStr::from_bytes(&bytes)),
            dev: stat.vst_dev as u64,
            ino: stat.vst_ino,
        });
    }
    Some(files)
}

#[cfg(target_os = "linux")]
fn list_writable(pid: u32, skip_unreadable: bool) -> Option<Vec<WritableFile>> {
    let base = PathBuf::from(format!("/proc/{pid}"));
    // Outer `None`: cannot be read, inner `None`: not a file it writes.
    let writable = |fd: std::fs::DirEntry| -> Option<Option<WritableFile>> {
        let flags = std::fs::read_to_string(base.join("fdinfo").join(fd.file_name())).ok()?;
        let raw = flags.lines().find_map(|l| l.strip_prefix("flags:"))?;
        if u32::from_str_radix(raw.trim(), 8).ok()? & libc::O_ACCMODE as u32 == libc::O_RDONLY as u32 {
            return Some(None);
        }
        let path = std::fs::read_link(fd.path()).ok()?;
        let metadata = std::fs::metadata(fd.path()).ok()?;
        Some(metadata.is_file().then(|| WritableFile { path, dev: metadata.dev(), ino: metadata.ino() }))
    };
    let mut files = Vec::new();
    for entry in std::fs::read_dir(base.join("fd")).ok()? {
        match entry.ok().and_then(writable) {
            Some(file) => files.extend(file),
            None if skip_unreadable => {}
            None => return None,
        }
    }
    Some(files)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn list_writable(_: u32, _: bool) -> Option<Vec<WritableFile>> {
    None
}

pub fn next_poll(alive_for: Duration) -> Duration {
    if alive_for < Duration::from_secs(20) {
        Duration::from_secs(1)
    } else if alive_for < Duration::from_secs(10 * 60) {
        Duration::from_secs(5)
    } else {
        Duration::from_secs(30)
    }
}
