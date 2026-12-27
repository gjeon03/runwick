//! Which conversations a CLI has open now. Neither CLI documents a way to ask, so anything that
//! does not look as expected counts as "cannot tell", never as "not running".
//!
//! - Claude Code writes `<config>/sessions/<pid>.json` for each running CLI.
//! - Codex keeps the transcript of its conversation open for writing. With its shared background
//!   server it is the server that does, also after the terminal's CLI ended.

use crate::gui_token::proc as process;
use crate::records::locate::Roots;
use crate::sessions::{open_for_writing, pty};
use runwick_core::api::import::Running;
use runwick_core::api::sessions::{SessionId, Tool};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// Claude Code writes its file after it started; a process that got the pid later started later.
const START_SLACK_MS: u64 = 2_000;
/// Parent processes looked at, at most.
const MAX_DEPTH: usize = 32;

/// Subcommands of Codex without a terminal of a person. A server can hold conversations that are
/// long over, and one of a terminal it does not show.
const CODEX_PROGRAMS: &[&str] = &["app-server", "exec-server", "remote-control", "mcp-server", "exec", "e"];

/// The CLIs running on this computer at one moment.
#[derive(Default)]
pub struct Scan {
    held: HashMap<(Tool, String), Running>,
    /// Conversations a run of Runwick has open, also one it changed to by itself (`/clear`).
    ours: HashMap<(Tool, String), SessionId>,
    /// Folders of CLIs that say nothing (usable) about their conversation.
    silent: Vec<(Tool, PathBuf)>,
}

impl Scan {
    /// `runs`: the processes of Runwick's own runs.
    pub fn now(roots: &Roots, runs: &HashMap<u32, SessionId>) -> Self {
        let mut scan = Scan::default();
        let clis: Vec<(u32, Tool)> = pty::all_pids().into_iter().filter_map(|pid| Some((pid, cli(pid)?))).collect();
        // The npm launcher of Codex only waits for the program it started.
        let launchers: HashSet<u32> = clis
            .iter()
            .filter(|(_, t)| *t == Tool::Codex)
            .filter_map(|(pid, _)| crate::collab::parent_pid(*pid))
            .collect();
        for (pid, tool) in clis {
            let program = tool == Tool::Codex && codex_program(pid);
            let state = if program { Running::Unknown } else { Running::Yes };
            let open = conversations(roots, tool, pid).unwrap_or_default();
            let run = above(pid).find_map(|p| runs.get(&p));
            if open.is_empty() && run.is_none() && !program && !launchers.contains(&pid) {
                scan.silent.extend(folder(pid).map(|dir| (tool, real(&dir))));
            }
            for id in open {
                scan.hold(tool, id, state, run);
            }
        }
        // A file of Claude Code counts whatever its process is called.
        for pid in claude_pids(roots) {
            if let Some(id) = claude_conversation(roots, pid) {
                scan.hold(Tool::Claude, id, Running::Yes, above(pid).find_map(|p| runs.get(&p)));
            }
        }
        scan
    }

    fn hold(&mut self, tool: Tool, id: String, state: Running, run: Option<&SessionId>) {
        let key = (tool, id);
        if let Some(session) = run {
            self.ours.insert(key.clone(), *session);
        }
        let known = self.held.entry(key).or_insert(state);
        if state == Running::Yes {
            *known = state;
        }
    }

    /// The Runwick session that has the conversation open.
    pub fn session(&self, tool: Tool, conversation: &str) -> Option<SessionId> {
        self.ours.get(&(tool, conversation.to_string())).copied()
    }

    pub fn of(&self, tool: Tool, conversation: &str, cwd: &str) -> Running {
        if let Some(state) = self.held.get(&(tool, conversation.to_string())) {
            return *state;
        }
        let cwd = real(Path::new(cwd));
        if self.silent.iter().any(|(t, dir)| *t == tool && *dir == cwd) { Running::Unknown } else { Running::No }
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

/// As the disk spells it: the same name can be written in composed or separate letters.
fn real(dir: &Path) -> PathBuf {
    dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf())
}

fn codex_program(pid: u32) -> bool {
    let args = process::cmdline(pid).map(|(args, _)| args).unwrap_or_default();
    args.iter().skip(1).any(|a| CODEX_PROGRAMS.contains(&a.as_str()))
}

fn above(pid: u32) -> impl Iterator<Item = u32> {
    std::iter::successors(Some(pid), |p| crate::collab::parent_pid(*p).filter(|up| *up > 1 && up != p)).take(MAX_DEPTH)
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

        /// A running script called `name`. It keeps `$1` (unless empty) open for writing, as Codex does.
        fn cli(&self, name: &str, args: &[&str]) -> Cli {
            use std::os::unix::fs::PermissionsExt;
            let bin = self.dir.path().join("bin");
            std::fs::create_dir_all(&bin).unwrap();
            let script = bin.join(name);
            let body = "#!/bin/sh\n[ -z \"$1\" ] || exec 3>>\"$1\"\necho up > \"$0.up\"\nread -r _\n";
            std::fs::write(&script, body).unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
            let mut cmd = Command::new(&script);
            cmd.args(args).current_dir(&self.cwd).stdin(std::process::Stdio::piped());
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
            Scan::now(&self.roots, &HashMap::new()).of(tool, A, &self.cwd.to_string_lossy())
        }
    }

    #[test]
    fn claude_code_runs_while_the_process_of_its_file_lives() {
        let h = Home::new();
        assert_eq!(h.state(Tool::Claude), Running::No);
        let cli = h.cli("claude", &[]);
        let now = chrono::Utc::now().timestamp_millis();
        assert_eq!(h.state(Tool::Claude), Running::Unknown, "it does not say which conversation it has");
        let elsewhere = Scan::now(&h.roots, &HashMap::new()).of(Tool::Claude, A, "/elsewhere");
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
        let cli = h.cli("claude", &[]);
        h.says(cli.0.id(), chrono::Utc::now().timestamp_millis() - 600_000);
        assert_eq!(h.state(Tool::Claude), if cfg!(target_os = "macos") { Running::Unknown } else { Running::Yes });
    }

    #[test]
    fn our_own_runs_are_not_a_reason_to_doubt() {
        let h = Home::new();
        let cli = h.cli("claude", &[]);
        let session = uuid::Uuid::now_v7();
        let scan = || Scan::now(&h.roots, &HashMap::from([(cli.0.id(), session)]));
        assert_eq!(scan().of(Tool::Claude, A, &h.cwd.to_string_lossy()), Running::No);
        assert_eq!(scan().session(Tool::Claude, A), None);
        // `/clear` in it: a conversation Runwick has no record of.
        h.says(cli.0.id(), chrono::Utc::now().timestamp_millis());
        assert_eq!(scan().session(Tool::Claude, A), Some(session));
    }

    #[test]
    fn codex_runs_while_it_writes_the_transcript() {
        let h = Home::new();
        let file = h.roots.codex.join(format!("rollout-2026-12-28T10-00-00-{A}.jsonl"));
        std::fs::write(&file, "").unwrap();
        assert_eq!(h.state(Tool::Codex), Running::No);
        let cli = h.cli("codex", &[file.to_str().unwrap()]);
        assert_eq!(h.state(Tool::Codex), Running::Yes);
        assert_eq!(conversation_above(&h.roots, cli.0.id()), Some(Ok((Tool::Codex, A.into()))));
        drop(cli);
        assert_eq!(h.state(Tool::Codex), Running::No);
    }

    #[test]
    fn a_codex_server_cannot_tell_whether_the_terminal_ended() {
        let h = Home::new();
        let file = h.roots.codex.join(format!("rollout-2026-12-28T10-00-00-{A}.jsonl"));
        std::fs::write(&file, "").unwrap();
        let server = h.cli("codex", &[file.to_str().unwrap(), "app-server"]);
        assert_eq!(h.state(Tool::Codex), Running::Unknown);
        drop(server);
        let _idle = h.cli("codex", &["", "app-server"]);
        assert_eq!(h.state(Tool::Codex), Running::No, "a server without the conversation");
    }

    #[test]
    fn a_codex_that_leaves_writing_to_a_server_is_a_reason_to_doubt() {
        let h = Home::new();
        let _cli = h.cli("codex", &[]);
        assert_eq!(h.state(Tool::Codex), Running::Unknown);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_folder_is_the_same_in_composed_and_separate_letters() {
        let mut h = Home::new();
        h.cwd = h.cwd.join("\u{1112}\u{1161}\u{11ab}");
        std::fs::create_dir_all(&h.cwd).unwrap();
        let _cli = h.cli("claude", &[]);
        let composed = h.cwd.with_file_name("한");
        let scan = Scan::now(&h.roots, &HashMap::new());
        assert_eq!(scan.of(Tool::Claude, A, composed.to_str().unwrap()), Running::Unknown);
    }
}
