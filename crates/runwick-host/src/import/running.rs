//! Which conversations a CLI has open now. Neither CLI documents a way to ask, so anything that
//! does not look as expected counts as "cannot tell", never as "not running".
//!
//! - Claude Code writes `<config>/sessions/<pid>.json` for each running CLI.
//! - Codex keeps the transcript of its conversation open for writing.

use crate::gui_token::proc as process;
use crate::records::locate::Roots;
use crate::sessions::{open_for_writing, pty};
use runwick_core::api::import::Running;
use runwick_core::api::sessions::Tool;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// Claude Code writes its file after it started; a process that got the pid later started later.
const START_SLACK_MS: u64 = 2_000;
/// Parent processes looked at, at most.
const MAX_DEPTH: usize = 32;

/// The CLIs running on this computer at one moment.
#[derive(Default)]
pub struct Scan {
    claude: HashSet<String>,
    /// Folders of Claude Code processes that say nothing (usable) about their conversation.
    silent_claude: Vec<PathBuf>,
    codex: HashSet<String>,
    /// Folders of Codex processes whose open files could not be read.
    silent_codex: Vec<PathBuf>,
}

impl Scan {
    /// `ours`: the processes of Runwick's own runs, whose conversations Runwick knows.
    pub fn now(roots: &Roots, ours: &HashSet<u32>) -> Self {
        let mut scan = Scan::default();
        for pid in pty::all_pids() {
            let Some(tool) = cli(pid) else { continue };
            let open = conversations(roots, tool, pid);
            let (held, silent) = match tool {
                Tool::Claude => (&mut scan.claude, &mut scan.silent_claude),
                _ => (&mut scan.codex, &mut scan.silent_codex),
            };
            match open {
                Some(ids) => held.extend(ids),
                None if within(pid, ours) => {}
                None => silent.extend(folder(pid)),
            }
        }
        // A file of Claude Code counts whatever its process is called.
        for pid in claude_pids(roots) {
            scan.claude.extend(claude_conversation(roots, pid));
        }
        scan
    }

    pub fn of(&self, tool: Tool, conversation: &str, cwd: &str) -> Running {
        let (held, silent) = match tool {
            Tool::Claude => (&self.claude, &self.silent_claude),
            _ => (&self.codex, &self.silent_codex),
        };
        if held.contains(conversation) {
            Running::Yes
        } else if silent.iter().any(|dir| dir == Path::new(cwd)) {
            Running::Unknown
        } else {
            Running::No
        }
    }
}

/// The CLI above process `pid` and the conversation it has open: `Err` with the CLI when it has
/// none that is certain, `None` outside every CLI.
pub fn conversation_above(roots: &Roots, pid: u32) -> Option<Result<(Tool, String), Tool>> {
    let (tool, pid) = above(pid).find_map(|p| Some((cli(p)?, p)))?;
    let mut ids = conversations(roots, tool, pid).unwrap_or_default().into_iter();
    Some(match (ids.next(), ids.next()) {
        (Some(id), None) => Ok((tool, id)),
        _ => Err(tool),
    })
}

fn above(pid: u32) -> impl Iterator<Item = u32> {
    std::iter::successors(Some(pid), |p| crate::collab::parent_pid(*p).filter(|up| *up > 1 && up != p)).take(MAX_DEPTH)
}

fn within(pid: u32, runs: &HashSet<u32>) -> bool {
    above(pid).any(|p| runs.contains(&p))
}

/// What `pid` has open; `None` when it does not say.
fn conversations(roots: &Roots, tool: Tool, pid: u32) -> Option<HashSet<String>> {
    match tool {
        Tool::Claude => claude_conversation(roots, pid).map(|id| HashSet::from([id])),
        _ => codex_conversations(roots, pid),
    }
}

/// Whether `pid` is one of the CLIs, by its program or the script an interpreter runs.
fn cli(pid: u32) -> Option<Tool> {
    let base = |s: &str| Path::new(s).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let named = |name: &str| match name {
        "claude" => Some(Tool::Claude),
        "codex" => Some(Tool::Codex),
        _ => None,
    };
    let exe = process::name(pid)?;
    if let Some(tool) = named(&exe) {
        return Some(tool);
    }
    let (args, _) = process::cmdline(pid)?;
    // The installed file of Claude Code is named after its version.
    if let Some(tool) = args.first().and_then(|a| named(&base(a))) {
        return Some(tool);
    }
    let interpreter = matches!(exe.as_str(), "sh" | "bash" | "dash" | "zsh" | "node" | "bun");
    interpreter.then(|| args.get(1).and_then(|a| named(&base(a)))).flatten()
}

fn claude_dir(roots: &Roots) -> PathBuf {
    roots.claude.with_file_name("sessions")
}

fn claude_pids(roots: &Roots) -> Vec<u32> {
    let names = std::fs::read_dir(claude_dir(roots)).into_iter().flatten().flatten();
    names.filter_map(|e| e.file_name().to_str()?.strip_suffix(".json")?.parse().ok()).collect()
}

fn claude_conversation(roots: &Roots, pid: u32) -> Option<String> {
    let started = pty::started_at_ms(&pty::proc(pid)?);
    let file = std::fs::read(claude_dir(roots).join(format!("{pid}.json"))).ok()?;
    let v: serde_json::Value = serde_json::from_slice(&file).ok()?;
    let written = v.get("startedAt")?.as_u64()?;
    if started.is_some_and(|s| s > written + START_SLACK_MS) {
        return None;
    }
    Uuid::parse_str(v.get("sessionId")?.as_str()?).ok().map(|id| id.to_string())
}

fn codex_conversations(roots: &Roots, pid: u32) -> Option<HashSet<String>> {
    let files = open_for_writing(pid)?;
    let root = roots.codex.canonicalize().unwrap_or_else(|_| roots.codex.clone());
    let id = |path: &PathBuf| {
        let name = path.file_name()?.to_str()?.strip_prefix("rollout-")?.strip_suffix(".jsonl")?;
        // `<date>-<uuid>`
        let id = name.get(name.len().checked_sub(36)?..)?;
        (path.starts_with(&root)).then(|| Uuid::parse_str(id).ok())?.map(|id| id.to_string())
    };
    Some(files.iter().filter_map(id).collect())
}

#[cfg(target_os = "macos")]
fn folder(pid: u32) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    // SAFETY: the C layout consists only of integers and fixed-size integer arrays.
    let mut info: libc::proc_vnodepathinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of_val(&info) as i32;
    // SAFETY: `info` is writable for `size` bytes.
    let got = unsafe {
        libc::proc_pidinfo(
            pid as i32,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            (&mut info as *mut libc::proc_vnodepathinfo).cast(),
            size,
        )
    };
    if got != size {
        return None;
    }
    let path = info.pvi_cdir.vip_path.as_flattened();
    let bytes: Vec<u8> = path.iter().take_while(|c| **c != 0).map(|c| *c as u8).collect();
    (!bytes.is_empty()).then(|| PathBuf::from(std::ffi::OsStr::from_bytes(&bytes)))
}

#[cfg(not(target_os = "macos"))]
fn folder(pid: u32) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Child, Command};

    const A: &str = "11111111-1111-4111-8111-111111111111";

    struct Cli(Child);

    impl Drop for Cli {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    struct Home {
        dir: tempfile::TempDir,
        roots: Roots,
        cwd: PathBuf,
    }

    impl Home {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let base = dir.path().canonicalize().unwrap();
            let roots = Roots { claude: base.join("claude/projects"), codex: base.join("codex/sessions") };
            std::fs::create_dir_all(base.join("claude/sessions")).unwrap();
            std::fs::create_dir_all(&roots.codex).unwrap();
            let cwd = base.join("work");
            std::fs::create_dir_all(&cwd).unwrap();
            Home { dir, roots, cwd }
        }

        /// A running script called `name`. It keeps `$1` open for writing, as Codex does.
        fn cli(&self, name: &str, file: Option<&Path>) -> Cli {
            use std::os::unix::fs::PermissionsExt;
            let bin = self.dir.path().join("bin");
            std::fs::create_dir_all(&bin).unwrap();
            let script = bin.join(name);
            let body = "#!/bin/sh\n[ -z \"$1\" ] || exec 3>>\"$1\"\necho up > \"$0.up\"\nread -r _\n";
            std::fs::write(&script, body).unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
            let mut cmd = Command::new(&script);
            cmd.args(file).current_dir(&self.cwd).stdin(std::process::Stdio::piped());
            let cli = Cli(cmd.spawn().unwrap());
            let up = bin.join(format!("{name}.up"));
            for _ in 0..200 {
                if up.exists() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            cli
        }

        fn says(&self, pid: u32, started_at: i64) {
            let v = serde_json::json!({"pid": pid, "sessionId": A, "startedAt": started_at});
            std::fs::write(claude_dir(&self.roots).join(format!("{pid}.json")), v.to_string()).unwrap();
        }

        fn state(&self, tool: Tool) -> Running {
            Scan::now(&self.roots, &HashSet::new()).of(tool, A, &self.cwd.to_string_lossy())
        }
    }

    #[test]
    fn claude_code_runs_while_the_process_of_its_file_lives() {
        let h = Home::new();
        assert_eq!(h.state(Tool::Claude), Running::No);
        let cli = h.cli("claude", None);
        let now = chrono::Utc::now().timestamp_millis();
        assert_eq!(h.state(Tool::Claude), Running::Unknown, "it does not say which conversation it has");
        let elsewhere = Scan::now(&h.roots, &HashSet::new()).of(Tool::Claude, A, "/elsewhere");
        assert_eq!(elsewhere, Running::No, "a CLI in another folder");
        h.says(cli.0.id(), now);
        assert_eq!(h.state(Tool::Claude), Running::Yes);
        assert_eq!(conversation_above(&h.roots, cli.0.id()), Some(Ok((Tool::Claude, A.into()))));
        drop(cli);
        assert_eq!(h.state(Tool::Claude), Running::No, "the file stayed after a crash");
    }

    #[test]
    fn a_file_older_than_its_process_belongs_to_an_earlier_one() {
        let h = Home::new();
        let cli = h.cli("claude", None);
        h.says(cli.0.id(), chrono::Utc::now().timestamp_millis() - 600_000);
        assert_eq!(h.state(Tool::Claude), if cfg!(target_os = "macos") { Running::Unknown } else { Running::Yes });
    }

    #[test]
    fn our_own_runs_are_not_a_reason_to_doubt() {
        let h = Home::new();
        let cli = h.cli("claude", None);
        let scan = Scan::now(&h.roots, &HashSet::from([cli.0.id()]));
        assert_eq!(scan.of(Tool::Claude, A, &h.cwd.to_string_lossy()), Running::No);
    }

    #[test]
    fn codex_runs_while_it_writes_the_transcript() {
        let h = Home::new();
        let file = h.roots.codex.join(format!("rollout-2026-12-28T10-00-00-{A}.jsonl"));
        std::fs::write(&file, "").unwrap();
        assert_eq!(h.state(Tool::Codex), Running::No);
        let cli = h.cli("codex", Some(&file));
        assert_eq!(h.state(Tool::Codex), Running::Yes);
        assert_eq!(conversation_above(&h.roots, cli.0.id()), Some(Ok((Tool::Codex, A.into()))));
        drop(cli);
        assert_eq!(h.state(Tool::Codex), Running::No);
    }
}
