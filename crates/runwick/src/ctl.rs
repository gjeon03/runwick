//! `runwick ctl …`: how the assistant session operates Runwick from its terminal. Every command is
//! one request of `ctl.*` (see `runwick_core::api::ctl`); the host accepts it only from the
//! assistant's own process tree and decides what needs the person's confirmation. This module adds
//! no rule of its own: it maps words to requests and answers to text.
//!
//! Output for programs goes to stdout (references, rows, `--json`); explanations go to stderr.
//! Lists are one tab-separated row per item with the reference first.

use crate::agent::{self, Client, Fail, exit, read_arg};
use clap::{Args, Subcommand, ValueEnum};
use runwick_core::api::ctl::*;
use runwick_core::api::sessions::Tool;
use runwick_core::rpc::{RpcError, codes};
use serde::Serialize;
use std::time::Duration;

/// How long a command that may ask the person waits for its answer. The host waits for the
/// person at most 300 s (`CONFIRM_WAIT`) and then answers "declined", so the command must still
/// be listening when that answer comes.
pub const CONFIRM_READ_TIMEOUT: Duration = Duration::from_secs(330);

/// A `wait` is answered when its own time is up; the read waits this much longer.
const WAIT_SLACK: Duration = Duration::from_secs(30);

pub(crate) const CODES: &str = "종료 코드 / exit codes: 0 성공 ok · 1 요청 실패 error · 4 호스트 연결 실패 host unreachable · 5 대기 시간 초과 wait timed out · 6 사람이 거절했거나 답이 없음 declined or unanswered\n비서에서만 쓸 수 있어요 / only the Runwick assistant can run these";

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum SessionCli {
    Claude,
    Codex,
    Shell,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum DelegateCli {
    Claude,
    Codex,
}

impl From<SessionCli> for Tool {
    fn from(c: SessionCli) -> Tool {
        match c {
            SessionCli::Claude => Tool::Claude,
            SessionCli::Codex => Tool::Codex,
            SessionCli::Shell => Tool::Shell,
        }
    }
}

impl From<DelegateCli> for Tool {
    fn from(c: DelegateCli) -> Tool {
        match c {
            DelegateCli::Claude => Tool::Claude,
            DelegateCli::Codex => Tool::Codex,
        }
    }
}

#[derive(Subcommand, Debug, PartialEq)]
pub enum CtlCommand {
    /// 창이 지금 보고 있는 프로젝트·작업 공간·세션 / Where the window looks now
    #[command(after_help = CODES)]
    Where {
        #[arg(long)]
        json: bool,
    },
    /// 창에서 그 자리를 열어요 / Show a place in the window
    #[command(after_help = CODES)]
    Show {
        /// p:<프로젝트>, w:<프로젝트>/<작업 공간>, s:<세션> / a reference
        target: String,
        #[arg(long)]
        json: bool,
    },
    /// 프로젝트 목록 / List projects
    #[command(after_help = CODES)]
    Projects {
        #[arg(long)]
        json: bool,
    },
    /// 프로젝트의 작업 공간 목록 / List the workspaces of a project
    #[command(after_help = CODES)]
    Workspaces {
        /// 프로젝트 참조 / Project reference
        project: String,
        #[arg(long)]
        json: bool,
    },
    /// 프로젝트 등록·이름·그룹·즐겨찾기·보관 / Add, rename, group, favorite or archive a project
    #[command(after_help = CODES)]
    Project {
        #[command(subcommand)]
        cmd: ProjectCommand,
    },
    /// 프로젝트 그룹 목록 / List project groups
    #[command(after_help = CODES)]
    Groups {
        #[arg(long)]
        json: bool,
    },
    /// 프로젝트 그룹 만들기·이름·삭제 / Create, rename or delete a project group
    #[command(after_help = CODES)]
    Group {
        #[command(subcommand)]
        cmd: GroupCommand,
    },
    /// worktree 만들기·지우기 / Create or remove a worktree
    #[command(after_help = CODES)]
    Worktree {
        #[command(subcommand)]
        cmd: WorktreeCommand,
    },
    /// 세션 목록 / List sessions
    #[command(after_help = CODES)]
    Sessions {
        /// 이 프로젝트의 세션만 / Only the sessions of this project
        #[arg(long, value_name = "PROJECT")]
        project: Option<String>,
        /// 멈추지 않은 세션만 / Only sessions that run
        #[arg(long, conflicts_with = "waiting")]
        running: bool,
        /// 사람의 답을 기다리는 세션만 / Only sessions that wait for the person
        #[arg(long)]
        waiting: bool,
        #[arg(long)]
        json: bool,
    },
    /// 세션 시작·이름·멈추기·보관 / Start, rename, stop or archive a session
    #[command(after_help = CODES)]
    Session {
        #[command(subcommand)]
        cmd: SessionCommand,
    },
    /// 다른 CLI에 일을 맡기고 끝나면 결과를 받아요 (실행 한도를 넘으면 사람이 확인해요) / Hand work to another CLI and get its result (the person confirms past the run limit)
    #[command(after_help = CODES)]
    Delegate(DelegateArgs),
    /// 세션에 내용을 보내요 (비서가 시작했거나 일을 맡긴 Claude·Codex 세션이 아니면 사람이 확인해요) / Send text to a session (the person confirms unless it is a Claude or Codex session you started or delegated to)
    #[command(after_help = CODES)]
    Send {
        /// 세션 참조 / Session reference
        target: String,
        /// 보낼 내용 (`-`이면 표준 입력) / The text (`-` reads stdin)
        text: String,
    },
    /// 세션의 최근 대화를 읽어요 / Read the last lines of a session's conversation
    #[command(after_help = CODES)]
    Read {
        /// 세션 참조 / Session reference
        target: String,
        /// 읽을 줄 수 (1~200, 기본 20) / How many lines (1 to 200, default 20)
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=200))]
        last: Option<u32>,
        #[arg(long)]
        json: bool,
    },
    /// 대화 기록에서 낱말을 찾아요 / Search conversation records
    #[command(after_help = CODES)]
    Search {
        /// 모두 들어 있어야 하는 낱말 ("따옴표"는 한 덩어리) / Words that all appear
        text: String,
        #[arg(long)]
        json: bool,
    },
    /// 세션이 이번 차례를 마칠 때까지 기다려요 / Wait until a session finished its turn
    #[command(after_help = CODES)]
    Wait {
        /// 세션 참조 / Session reference
        target: String,
        /// 최대 대기 초 (1~3600, 기본 600) / Seconds to wait (1 to 3600, default 600)
        #[arg(long, default_value_t = 600, value_parser = clap::value_parser!(u32).range(1..=3600))]
        timeout: u32,
        #[arg(long)]
        json: bool,
    },
    /// 노트 목록 / List notes
    #[command(after_help = CODES)]
    Notes {
        /// 이 프로젝트의 노트만 / Only the notes of this project
        #[arg(long, value_name = "PROJECT")]
        project: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// 노트 쓰기·덧붙이기·지우기 / Add to, append to or delete a note
    #[command(after_help = CODES)]
    Note {
        #[command(subcommand)]
        cmd: NoteCommand,
    },
}

#[derive(Subcommand, Debug, PartialEq)]
pub enum ProjectCommand {
    /// 폴더를 프로젝트로 등록해요 / Register a folder as a project
    #[command(after_help = CODES)]
    Add {
        folder: String,
        /// 새 프로젝트의 이름 / Name of a new project
        #[arg(long)]
        name: Option<String>,
        /// 넣을 그룹의 이름 / Name of the group to put it in
        #[arg(long)]
        group: Option<String>,
    },
    /// 프로젝트를 그룹에 넣거나 빼요 / Put a project into a group or take it out
    #[command(after_help = CODES)]
    Group {
        project: String,
        /// 그룹의 이름 / Name of the group
        #[arg(required_unless_present = "none")]
        group: Option<String>,
        /// 그룹에서 빼요 / Take it out of its group
        #[arg(long, conflicts_with = "group")]
        none: bool,
    },
    /// 프로젝트 이름을 바꿔요 / Rename a project
    #[command(after_help = CODES)]
    Rename { project: String, name: String },
    /// 즐겨찾기로 두거나 풀어요 / Mark or unmark a project as favorite
    #[command(after_help = CODES)]
    Favorite {
        project: String,
        /// 즐겨찾기를 풀어요 / Remove the mark
        #[arg(long)]
        off: bool,
    },
    /// 프로젝트를 보관해요 (사람이 확인해요) / Archive a project (the person confirms)
    #[command(after_help = CODES)]
    Archive { project: String },
}

#[derive(Subcommand, Debug, PartialEq)]
pub enum GroupCommand {
    /// 그룹을 만들어요 / Create a group
    #[command(after_help = CODES)]
    New { name: String },
    /// 그룹 이름을 바꿔요 / Rename a group
    #[command(after_help = CODES)]
    Rename { group: String, name: String },
    /// 그룹만 지워요. 프로젝트는 남아요 / Delete a group; its projects stay
    #[command(after_help = CODES)]
    Delete { group: String },
}

#[derive(Subcommand, Debug, PartialEq)]
pub enum WorktreeCommand {
    /// 프로젝트에서 새 branch의 worktree를 만들어요 / Create a worktree on a new branch
    #[command(after_help = CODES)]
    New {
        project: String,
        #[arg(long)]
        branch: String,
    },
    /// worktree를 지워요 (사람이 확인해요) / Remove a worktree (the person confirms)
    #[command(after_help = CODES)]
    Remove {
        /// 작업 공간 참조 / Workspace reference
        target: String,
    },
}

#[derive(Subcommand, Debug, PartialEq)]
pub enum SessionCommand {
    /// 사람이 쓸 세션을 시작해요 (실행 한도를 넘으면 사람이 확인해요) / Start a session for the person to work in (the person confirms past the run limit)
    #[command(after_help = CODES)]
    Start(StartArgs),
    /// 세션 이름을 바꿔요 / Rename a session
    #[command(after_help = CODES)]
    Rename { target: String, title: String },
    /// 세션의 실행을 멈춰요 (사람이 확인해요) / Stop a session's run (the person confirms)
    #[command(after_help = CODES)]
    Stop { target: String },
    /// 세션을 보관해요 (사람이 확인해요) / Archive a session (the person confirms)
    #[command(after_help = CODES)]
    Archive { target: String },
}

#[derive(Args, Debug, PartialEq)]
pub struct StartArgs {
    /// 작업 공간, 또는 기본 작업 공간을 쓰는 프로젝트 / A workspace, or a project for its default workspace
    pub place: String,
    /// 시작할 CLI / CLI to start
    #[arg(long, value_enum)]
    pub cli: SessionCli,
    /// 세션 제목 / Session title
    #[arg(long)]
    pub title: Option<String>,
    /// 첫 메시지 (`-`이면 표준 입력, 셸은 받지 않아요) / First message (`-` reads stdin; a shell takes none)
    #[arg(long, value_name = "TEXT")]
    pub prompt: Option<String>,
}

#[derive(Args, Debug, PartialEq)]
pub struct DelegateArgs {
    /// 작업 공간, 또는 기본 작업 공간을 쓰는 프로젝트 / A workspace, or a project for its default workspace
    pub place: String,
    /// 맡길 CLI / CLI to start
    #[arg(long, value_enum)]
    pub cli: DelegateCli,
    /// 새 branch의 별도 worktree에서 일해요 / Work in a separate git worktree on this new branch
    #[arg(long, value_name = "BRANCH")]
    pub split: Option<String>,
    /// 역할 표시명, 예: 검토 / Role shown to people, e.g. "review"
    #[arg(long)]
    pub role: Option<String>,
    /// 짧은 제목 (없으면 내용의 첫 줄) / Short title (default: first line of the task)
    #[arg(long)]
    pub title: Option<String>,
    /// 같은 키로 다시 부르면 새로 만들지 않고 같은 일을 돌려줘요 / Idempotency key
    #[arg(long)]
    pub key: Option<String>,
    /// 맡길 내용 (`-`이면 표준 입력) / The task (`-` reads stdin)
    pub task: String,
}

#[derive(Subcommand, Debug, PartialEq)]
pub enum NoteCommand {
    /// 프로젝트에 노트를 써요 / Add a note to a project
    #[command(after_help = CODES)]
    Add {
        #[arg(long, value_name = "PROJECT")]
        project: String,
        #[arg(long)]
        title: String,
        /// 내용 (`-`이면 표준 입력) / The text (`-` reads stdin)
        body: String,
    },
    /// 노트 끝에 덧붙여요 / Append to a note
    #[command(after_help = CODES)]
    Append {
        /// 노트 참조 (n:<id>) / Note reference
        target: String,
        /// 덧붙일 내용 (`-`이면 표준 입력) / The text (`-` reads stdin)
        text: String,
    },
    /// 노트를 지워요 (사람이 확인해요) / Delete a note (the person confirms)
    #[command(after_help = CODES)]
    Delete { target: String },
}

impl CtlCommand {
    /// How long the command listens for the host's answer; `None` is the client's default. A
    /// command that may ask the person waits longer than the person may take.
    pub fn read_timeout(&self) -> Option<Duration> {
        match self {
            CtlCommand::Project { cmd: ProjectCommand::Archive { .. } }
            | CtlCommand::Group { cmd: GroupCommand::Delete { .. } }
            | CtlCommand::Worktree { .. }
            | CtlCommand::Session {
                cmd: SessionCommand::Start(_) | SessionCommand::Stop { .. } | SessionCommand::Archive { .. },
            }
            | CtlCommand::Delegate(_)
            | CtlCommand::Send { .. }
            | CtlCommand::Note { cmd: NoteCommand::Delete { .. } } => Some(CONFIRM_READ_TIMEOUT),
            CtlCommand::Wait { timeout, .. } => Some(Duration::from_secs(u64::from(*timeout)) + WAIT_SLACK),
            _ => None,
        }
    }
}

/// Run a `ctl` command; returns the process exit code.
pub fn run(cmd: CtlCommand) -> i32 {
    agent::finish(dispatch(cmd), &mut std::io::stderr())
}

fn dispatch(cmd: CtlCommand) -> Result<i32, Fail> {
    // Text read from standard input comes before the connection: nothing waits at the host.
    let timeout = cmd.read_timeout();
    let cmd = read_inputs(cmd)?;
    let mut c = Client::connect(timeout)?;
    match cmd {
        CtlCommand::Where { json } => {
            let w = c.call::<CtlWhere>(())?;
            if json {
                return print_json(&w);
            }
            for (what, place) in [("project", &w.project), ("workspace", &w.workspace), ("session", &w.session)] {
                if let Some(p) = place {
                    println!("{what}\t{}\t{}", p.reference, p.label);
                }
            }
            if !w.window_open {
                eprintln!("열린 창이 없어요. 마지막으로 본 자리예요 / no window is open; this is where it looked last");
            }
            Ok(exit::OK)
        }
        CtlCommand::Show { target, json } => {
            let shown = c.call::<CtlShow>(Target { target })?;
            if json {
                return print_json(&shown);
            }
            println!("{}", shown.place.reference);
            eprintln!(
                "{}",
                if shown.window_open {
                    "창에 보여 달라고 했어요 / asked the window to show it"
                } else {
                    "열린 창이 없어서 보여 주지 못했어요 / no window is open to show it"
                }
            );
            Ok(exit::OK)
        }
        CtlCommand::Projects { json } => {
            let rows = c.call::<CtlProjects>(())?;
            if json {
                return print_json(&rows);
            }
            for r in &rows {
                let p = &r.project;
                let mut flags = Vec::new();
                if p.favorite {
                    flags.push("favorite");
                }
                if !p.root_exists {
                    flags.push("folder-missing");
                }
                let group = r.group.as_deref().unwrap_or("-");
                println!("{}\t{}\t{}\t{group}\t{}", r.place.reference, p.name, r.place.label, flags.join(","));
            }
            none_note(rows.is_empty(), "프로젝트가 없어요 / no projects");
            Ok(exit::OK)
        }
        CtlCommand::Workspaces { project, json } => {
            let rows = c.call::<CtlWorkspaces>(Target { target: project })?;
            if json {
                return print_json(&rows);
            }
            for r in &rows {
                println!(
                    "{}\t{}\t{}\t{}",
                    r.place.reference,
                    r.workspace.name,
                    r.place.label,
                    r.workspace.branch.as_deref().unwrap_or("-")
                );
            }
            none_note(rows.is_empty(), "작업 공간이 없어요 / no workspaces");
            Ok(exit::OK)
        }
        CtlCommand::Project { cmd } => project(&mut c, cmd),
        CtlCommand::Groups { json } => {
            let rows = c.call::<CtlGroups>(())?;
            if json {
                return print_json(&rows);
            }
            for r in &rows {
                println!("{}\t{}\t{}", r.name, r.projects, r.id);
            }
            none_note(rows.is_empty(), "그룹이 없어요 / no groups");
            Ok(exit::OK)
        }
        CtlCommand::Group { cmd } => {
            let (name, said) = match cmd {
                GroupCommand::New { name } => {
                    (c.call::<CtlGroupNew>(GroupNew { name })?.name, "그룹을 만들었어요 / created the group")
                }
                GroupCommand::Rename { group, name } => {
                    let p = Rename { target: group, title: name };
                    (c.call::<CtlGroupRename>(p)?.name, "그룹 이름을 바꿨어요 / renamed the group")
                }
                GroupCommand::Delete { group } => {
                    c.call::<CtlGroupDelete>(Target { target: group.clone() })?;
                    (group, "그룹을 지웠어요. 프로젝트는 그대로예요 / deleted the group; its projects stay")
                }
            };
            println!("{name}");
            eprintln!("{said}");
            Ok(exit::OK)
        }
        CtlCommand::Worktree { cmd } => match cmd {
            WorktreeCommand::New { project, branch } => {
                let r = c.call::<CtlWorktreeNew>(WorktreeNew { project, branch })?;
                println!("{}", r.place.reference);
                eprintln!("worktree를 만들었어요 / created the worktree ({})", r.place.label);
                Ok(exit::OK)
            }
            WorktreeCommand::Remove { target } => {
                c.call::<CtlWorktreeRemove>(Target { target: target.clone() })?;
                println!("{target}");
                eprintln!("worktree를 지웠어요 / removed the worktree");
                Ok(exit::OK)
            }
        },
        CtlCommand::Sessions { project, running, waiting, json } => {
            let filter = match (running, waiting) {
                (true, _) => Some(SessionFilter::Running),
                (_, true) => Some(SessionFilter::Waiting),
                _ => None,
            };
            let rows = c.call::<CtlSessions>(SessionsIn { project, filter })?;
            if json {
                return print_json(&rows);
            }
            for r in &rows {
                println!("{}", session_row(r));
            }
            none_note(rows.is_empty(), "세션이 없어요 / no sessions");
            Ok(exit::OK)
        }
        CtlCommand::Session { cmd } => session(&mut c, cmd),
        CtlCommand::Delegate(a) => {
            let r = c.call::<CtlDelegate>(DelegateIn {
                place: a.place,
                tool: a.cli.into(),
                split: a.split,
                role: a.role,
                title: a.title,
                task: a.task,
                key: a.key,
            })?;
            let session = &r.session;
            println!("{}", session.place.reference);
            let what = if r.reused { "같은 키로 맡긴 일이 이미 있어요" } else { "맡겼어요" };
            eprintln!("{} 작업자에게 {what} ({} · {}) / delegated", session.tool.label(), r.receipt, r.status.label());
            eprintln!(
                "기다리기 / wait: runwick ctl wait {} · 결과 / result: runwick result {}",
                session.place.reference, r.receipt
            );
            Ok(delegated(r.status))
        }
        CtlCommand::Send { target, text } => {
            let r = c.call::<CtlSend>(SendText { target, text })?;
            println!("{}", r.session.place.reference);
            match r.receipt {
                Some(receipt) => eprintln!("{receipt} 접수했어요 / accepted"),
                None => eprintln!("세션에 보냈어요 / sent to the session"),
            }
            Ok(exit::OK)
        }
        CtlCommand::Read { target, last, json } => {
            let r = c.call::<CtlRead>(ReadLast { target, last: last.unwrap_or(0) })?;
            if json {
                return print_json(&r);
            }
            for line in &r.lines {
                let cut = if line.cut { " · (잘림 / cut)" } else { "" };
                println!("── {} · {}{cut}", word(&line.role), line.at.format("%Y-%m-%d %H:%M:%SZ"));
                println!("{}", line.text);
            }
            if r.more {
                eprintln!("더 오래된 줄이 있어요 (--last로 늘리기) / older lines exist (raise --last)");
            }
            none_note(r.lines.is_empty(), "읽을 대화가 없어요 / nothing to read");
            Ok(exit::OK)
        }
        CtlCommand::Search { text, json } => {
            let r = c.call::<CtlSearch>(SearchText { text })?;
            if json {
                return print_json(&r);
            }
            for h in &r.hits {
                println!(
                    "{}\t{}\t{}\t{}\t{}\t{}\t{}",
                    h.session.reference,
                    h.project,
                    word(&h.tool),
                    word(&h.role),
                    h.at.format("%Y-%m-%d %H:%M:%SZ"),
                    if h.in_reach { "reach" } else { "read-only" },
                    one_line(&h.snippet)
                );
            }
            eprintln!("{}건 중 {}건 / showing {} of {}", r.total, r.hits.len(), r.hits.len(), r.total);
            if r.incomplete > 0 {
                eprintln!(
                    "읽지 못한 기록이 {}개 있어요. 더 있을 수 있어요 / {} records could not be read whole",
                    r.incomplete, r.incomplete
                );
            }
            Ok(exit::OK)
        }
        CtlCommand::Wait { target, timeout, json } => {
            let r = c.call::<CtlWait>(WaitTurn { target, timeout_secs: timeout })?;
            if json {
                print_json(&r)?;
            } else {
                println!("{}", session_row(&r.session));
                eprintln!(
                    "{}",
                    if r.timed_out {
                        "아직 끝나지 않았어요. 다시 기다리거나 runwick ctl read로 보세요 / not finished yet; wait again or read it"
                    } else {
                        "이번 차례가 끝났어요 / the turn finished"
                    }
                );
            }
            Ok(if r.timed_out { exit::TIMEOUT } else { exit::OK })
        }
        CtlCommand::Notes { project, json } => {
            let rows = c.call::<CtlNotes>(NotesIn { project })?;
            if json {
                return print_json(&rows);
            }
            for n in &rows {
                println!(
                    "{}\t{}\t{}\t{}\t{}{}",
                    n.reference,
                    n.project.as_ref().map(|p| p.reference.as_str()).unwrap_or("-"),
                    n.title,
                    n.updated_at.format("%Y-%m-%d %H:%M:%SZ"),
                    escape_lines(&n.body),
                    if n.cut { " (잘림 / cut)" } else { "" }
                );
            }
            none_note(rows.is_empty(), "노트가 없어요 / no notes");
            Ok(exit::OK)
        }
        CtlCommand::Note { cmd } => note(&mut c, cmd),
    }
}

/// How `ctl delegate` ends for the state its work is in once handed over. Work that already
/// failed (its worker could not start, for one) is an error: `NOT_ANSWERED` says the person
/// declined or did not answer, and the assistant does not try again another way after that.
/// `runwick delegate` of other sessions keeps 6 for it.
fn delegated(status: runwick_core::api::collab::ReqStatus) -> i32 {
    if status == runwick_core::api::collab::ReqStatus::Failed { exit::ERROR } else { exit::OK }
}

/// Replace every `-` text of a command with what standard input holds.
fn read_inputs(cmd: CtlCommand) -> Result<CtlCommand, Fail> {
    Ok(match cmd {
        CtlCommand::Session { cmd: SessionCommand::Start(mut a) } => {
            a.prompt = a.prompt.map(read_arg).transpose()?;
            CtlCommand::Session { cmd: SessionCommand::Start(a) }
        }
        CtlCommand::Delegate(mut a) => {
            a.task = read_arg(a.task)?;
            CtlCommand::Delegate(a)
        }
        CtlCommand::Send { target, text } => CtlCommand::Send { target, text: read_arg(text)? },
        CtlCommand::Note { cmd: NoteCommand::Add { project, title, body } } => {
            CtlCommand::Note { cmd: NoteCommand::Add { project, title, body: read_arg(body)? } }
        }
        CtlCommand::Note { cmd: NoteCommand::Append { target, text } } => {
            CtlCommand::Note { cmd: NoteCommand::Append { target, text: read_arg(text)? } }
        }
        other => other,
    })
}

fn project(c: &mut Client, cmd: ProjectCommand) -> Result<i32, Fail> {
    let (row, said) = match cmd {
        ProjectCommand::Add { folder, name, group } => (
            c.call::<CtlProjectAdd>(ProjectAdd { path: folder, name, group })?,
            "프로젝트로 등록했어요 / registered as a project",
        ),
        ProjectCommand::Group { project, group, none } => (
            c.call::<CtlProjectUpdate>(ProjectEdit {
                target: project,
                name: None,
                favorite: None,
                group: Some(group.unwrap_or_default()),
                archived: None,
            })?,
            if none {
                "그룹에서 뺐어요 / taken out of its group"
            } else {
                "그룹에 넣었어요 / put into the group"
            },
        ),
        ProjectCommand::Rename { project, name } => (
            c.call::<CtlProjectUpdate>(ProjectEdit {
                target: project,
                name: Some(name),
                favorite: None,
                group: None,
                archived: None,
            })?,
            "이름을 바꿨어요 / renamed",
        ),
        ProjectCommand::Favorite { project, off } => (
            c.call::<CtlProjectUpdate>(ProjectEdit {
                target: project,
                name: None,
                favorite: Some(!off),
                group: None,
                archived: None,
            })?,
            if off {
                "즐겨찾기를 풀었어요 / unmarked as favorite"
            } else {
                "즐겨찾기로 두었어요 / marked as favorite"
            },
        ),
        ProjectCommand::Archive { project } => (
            c.call::<CtlProjectUpdate>(ProjectEdit {
                target: project,
                name: None,
                favorite: None,
                group: None,
                archived: Some(true),
            })?,
            "보관했어요 / archived",
        ),
    };
    println!("{}", row.place.reference);
    eprintln!("{} · {said}", row.project.name);
    Ok(exit::OK)
}

fn session(c: &mut Client, cmd: SessionCommand) -> Result<i32, Fail> {
    match cmd {
        SessionCommand::Start(a) => {
            let r = c.call::<CtlSessionStart>(StartIn {
                place: a.place,
                tool: a.cli.into(),
                title: a.title,
                prompt: a.prompt,
            })?;
            println!("{}", r.place.reference);
            eprintln!("{} 세션을 시작했어요 / started ({})", r.tool.label(), r.place.label);
        }
        SessionCommand::Rename { target, title } => {
            let r = c.call::<CtlSessionRename>(Rename { target, title })?;
            println!("{}", r.place.reference);
            eprintln!("이름을 바꿨어요 / renamed");
        }
        SessionCommand::Stop { target } => {
            c.call::<CtlSessionStop>(Target { target: target.clone() })?;
            println!("{target}");
            eprintln!("실행을 멈췄어요 / stopped");
        }
        SessionCommand::Archive { target } => {
            c.call::<CtlSessionArchive>(Target { target: target.clone() })?;
            println!("{target}");
            eprintln!("보관했어요 / archived");
        }
    }
    Ok(exit::OK)
}

fn note(c: &mut Client, cmd: NoteCommand) -> Result<i32, Fail> {
    match cmd {
        NoteCommand::Add { project, title, body } => {
            let n = c.call::<CtlNoteAdd>(NoteAdd { project, title, body })?;
            println!("{}", n.reference);
            eprintln!("노트를 썼어요 / note added");
        }
        NoteCommand::Append { target, text } => {
            let n = c.call::<CtlNoteAppend>(NoteAppend { target, text })?;
            println!("{}", n.reference);
            eprintln!("노트에 덧붙였어요 / appended");
        }
        NoteCommand::Delete { target } => {
            c.call::<CtlNoteDelete>(Target { target: target.clone() })?;
            println!("{target}");
            eprintln!("노트를 지웠어요 / note deleted");
        }
    }
    Ok(exit::OK)
}

fn print_json<T: Serialize>(v: &T) -> Result<i32, Fail> {
    let text =
        serde_json::to_string_pretty(v).map_err(|e| Fail::from(RpcError::new(codes::INTERNAL, e.to_string())))?;
    println!("{text}");
    Ok(exit::OK)
}

/// The tab-separated row of a session: reference, title, CLI, state, workspace, and `mine` for a
/// session the assistant started or gave work to.
fn session_row(r: &SessionRow) -> String {
    format!(
        "{}\t{}\t{}\t{}\t{}\t{}",
        r.place.reference,
        r.place.label,
        word(&r.tool),
        word(&r.state),
        r.workspace.reference,
        if r.mine { "mine" } else { "" }
    )
}

/// The snake_case word of a plain enum, as the host's JSON spells it.
fn word<T: Serialize>(v: &T) -> String {
    match serde_json::to_value(v) {
        Ok(serde_json::Value::String(s)) => s,
        _ => String::new(),
    }
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Line breaks as `\n` so that a note stays one row.
fn escape_lines(text: &str) -> String {
    text.replace('\r', "").replace('\n', "\\n").replace('\t', " ")
}

fn none_note(empty: bool, text: &str) {
    if empty {
        eprintln!("{text}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cli, Command};
    use clap::{CommandFactory, Parser};
    use runwick_host::assistant::cards::CONFIRM_WAIT;

    fn parse(line: &str) -> CtlCommand {
        let args = std::iter::once("runwick").chain(["ctl"]).chain(line.split_whitespace());
        match Cli::try_parse_from(args) {
            Ok(Cli { command: Some(Command::Ctl { cmd }), .. }) => cmd,
            Ok(_) => panic!("not a ctl command: {line}"),
            Err(e) => panic!("{line}: {e}"),
        }
    }

    fn rejected(line: &str) -> bool {
        let args = std::iter::once("runwick").chain(["ctl"]).chain(line.split_whitespace());
        Cli::try_parse_from(args).is_err()
    }

    fn s(v: &str) -> String {
        v.to_string()
    }

    #[test]
    fn every_command_of_the_table_parses() {
        use CtlCommand as C;
        assert_eq!(parse("where"), C::Where { json: false });
        assert_eq!(parse("where --json"), C::Where { json: true });
        assert_eq!(parse("show s:ab12"), C::Show { target: s("s:ab12"), json: false });
        assert_eq!(parse("projects"), C::Projects { json: false });
        assert_eq!(parse("workspaces p:api --json"), C::Workspaces { project: s("p:api"), json: true });
        assert_eq!(
            parse("project add /tmp/x --name Shop"),
            C::Project { cmd: ProjectCommand::Add { folder: s("/tmp/x"), name: Some(s("Shop")), group: None } }
        );
        assert_eq!(
            parse("project add /tmp/x --group Work"),
            C::Project { cmd: ProjectCommand::Add { folder: s("/tmp/x"), name: None, group: Some(s("Work")) } }
        );
        assert_eq!(
            parse("project group p:api Work"),
            C::Project { cmd: ProjectCommand::Group { project: s("p:api"), group: Some(s("Work")), none: false } }
        );
        assert_eq!(
            parse("project group p:api --none"),
            C::Project { cmd: ProjectCommand::Group { project: s("p:api"), group: None, none: true } }
        );
        assert!(rejected("project group p:api") && rejected("project group p:api Work --none"));
        assert_eq!(parse("groups"), C::Groups { json: false });
        assert_eq!(parse("group new Work"), C::Group { cmd: GroupCommand::New { name: s("Work") } });
        assert_eq!(
            parse("group rename Work Home"),
            C::Group { cmd: GroupCommand::Rename { group: s("Work"), name: s("Home") } }
        );
        assert_eq!(parse("group delete Work"), C::Group { cmd: GroupCommand::Delete { group: s("Work") } });
        assert_eq!(
            parse("project rename p:api Billing"),
            C::Project { cmd: ProjectCommand::Rename { project: s("p:api"), name: s("Billing") } }
        );
        assert_eq!(
            parse("project favorite p:api"),
            C::Project { cmd: ProjectCommand::Favorite { project: s("p:api"), off: false } }
        );
        assert_eq!(
            parse("project favorite p:api --off"),
            C::Project { cmd: ProjectCommand::Favorite { project: s("p:api"), off: true } }
        );
        assert_eq!(parse("project archive p:api"), C::Project { cmd: ProjectCommand::Archive { project: s("p:api") } });
        assert_eq!(
            parse("worktree new p:api --branch fix-login"),
            C::Worktree { cmd: WorktreeCommand::New { project: s("p:api"), branch: s("fix-login") } }
        );
        assert_eq!(
            parse("worktree remove w:api/fix"),
            C::Worktree { cmd: WorktreeCommand::Remove { target: s("w:api/fix") } }
        );
        assert_eq!(parse("sessions"), C::Sessions { project: None, running: false, waiting: false, json: false });
        assert_eq!(
            parse("sessions --project p:api --running"),
            C::Sessions { project: Some(s("p:api")), running: true, waiting: false, json: false }
        );
        assert_eq!(
            parse("sessions --waiting --json"),
            C::Sessions { project: None, running: false, waiting: true, json: true }
        );
        assert_eq!(
            parse("session start p:api --cli shell"),
            C::Session {
                cmd: SessionCommand::Start(StartArgs {
                    place: s("p:api"),
                    cli: SessionCli::Shell,
                    title: None,
                    prompt: None
                })
            }
        );
        assert_eq!(
            parse("session start w:api/fix --cli codex --title Fix --prompt -"),
            C::Session {
                cmd: SessionCommand::Start(StartArgs {
                    place: s("w:api/fix"),
                    cli: SessionCli::Codex,
                    title: Some(s("Fix")),
                    prompt: Some(s("-")),
                })
            }
        );
        assert_eq!(
            parse("session rename s:ab12 New"),
            C::Session { cmd: SessionCommand::Rename { target: s("s:ab12"), title: s("New") } }
        );
        assert_eq!(parse("session stop s:ab12"), C::Session { cmd: SessionCommand::Stop { target: s("s:ab12") } });
        assert_eq!(
            parse("session archive s:ab12"),
            C::Session { cmd: SessionCommand::Archive { target: s("s:ab12") } }
        );
        assert_eq!(
            parse("delegate p:api --cli claude --split resp --role review --title T --key k1 -"),
            C::Delegate(DelegateArgs {
                place: s("p:api"),
                cli: DelegateCli::Claude,
                split: Some(s("resp")),
                role: Some(s("review")),
                title: Some(s("T")),
                key: Some(s("k1")),
                task: s("-"),
            })
        );
        assert_eq!(
            parse("delegate p:api --cli codex fix"),
            C::Delegate(DelegateArgs {
                place: s("p:api"),
                cli: DelegateCli::Codex,
                split: None,
                role: None,
                title: None,
                key: None,
                task: s("fix"),
            })
        );
        assert_eq!(parse("send s:ab12 hello"), C::Send { target: s("s:ab12"), text: s("hello") });
        assert_eq!(parse("send s:ab12 -"), C::Send { target: s("s:ab12"), text: s("-") });
        assert_eq!(parse("read s:ab12"), C::Read { target: s("s:ab12"), last: None, json: false });
        assert_eq!(parse("read s:ab12 --last 5"), C::Read { target: s("s:ab12"), last: Some(5), json: false });
        assert_eq!(parse("search login"), C::Search { text: s("login"), json: false });
        assert_eq!(parse("wait s:ab12"), C::Wait { target: s("s:ab12"), timeout: 600, json: false });
        assert_eq!(parse("wait s:ab12 --timeout 30"), C::Wait { target: s("s:ab12"), timeout: 30, json: false });
        assert_eq!(parse("notes"), C::Notes { project: None, json: false });
        assert_eq!(parse("notes --project p:api"), C::Notes { project: Some(s("p:api")), json: false });
        assert_eq!(
            parse("note add --project p:api --title Plan body"),
            C::Note { cmd: NoteCommand::Add { project: s("p:api"), title: s("Plan"), body: s("body") } }
        );
        assert_eq!(
            parse("note append n:3f text"),
            C::Note { cmd: NoteCommand::Append { target: s("n:3f"), text: s("text") } }
        );
        assert_eq!(parse("note delete n:3f"), C::Note { cmd: NoteCommand::Delete { target: s("n:3f") } });
    }

    #[test]
    fn running_and_waiting_exclude_each_other() {
        assert!(rejected("sessions --running --waiting"));
        assert!(!rejected("sessions --running"));
    }

    #[test]
    fn a_delegation_takes_no_shell_and_a_wait_stays_within_an_hour() {
        assert!(rejected("delegate p:api --cli shell task"));
        assert!(rejected("wait s:ab12 --timeout 0"));
        assert!(rejected("wait s:ab12 --timeout 3601"));
    }

    #[test]
    fn confirming_commands_wait_longer_than_the_person_may_take() {
        assert!(CONFIRM_READ_TIMEOUT > CONFIRM_WAIT);
        for line in [
            "project archive p:api",
            "group delete Work",
            "worktree new p:api --branch b",
            "worktree remove w:api/b",
            "session start p:api --cli claude",
            "session stop s:ab12",
            "session archive s:ab12",
            "delegate p:api --cli claude task",
            "send s:ab12 text",
            "note delete n:3f",
        ] {
            assert_eq!(parse(line).read_timeout(), Some(CONFIRM_READ_TIMEOUT), "{line}");
        }
        for line in [
            "where",
            "show s:ab12",
            "projects",
            "workspaces p:api",
            "project add /tmp/x",
            "project group p:api Work",
            "groups",
            "group new Work",
            "project rename p:api N",
            "project favorite p:api",
            "sessions",
            "session rename s:ab12 T",
            "read s:ab12",
            "search x",
            "notes",
            "note add --project p:api --title T b",
            "note append n:3f t",
        ] {
            assert_eq!(parse(line).read_timeout(), None, "{line}");
        }
        // A wait is answered when its own time is up, so the read waits a little longer.
        assert_eq!(parse("wait s:ab12 --timeout 30").read_timeout(), Some(Duration::from_secs(60)));
        assert!(parse("wait s:ab12").read_timeout().unwrap() > Duration::from_secs(600));
    }

    #[test]
    fn a_candidate_list_goes_to_stderr_whole() {
        let list =
            "여러 개와 맞아요:\n  p:api  /work/api\n  p:api-2  /work/api-2\n어느 쪽인지 물어보세요 / ask which one";
        let mut err = Vec::new();
        let code = agent::finish(Err(agent::Fail::from(RpcError::new(codes::INVALID, list))), &mut err);
        assert_eq!(code, exit::ERROR);
        assert_eq!(String::from_utf8(err).unwrap(), format!("runwick: {list}\n"));
    }

    #[test]
    fn a_declined_request_ends_with_the_not_answered_code() {
        let mut err = Vec::new();
        let code = agent::finish(Err(agent::Fail::from(RpcError::new(codes::DECLINED, "거절했어요"))), &mut err);
        assert_eq!(code, exit::NOT_ANSWERED);
        assert_eq!(String::from_utf8(err).unwrap(), "runwick: 거절했어요\n");
    }

    /// 6 says the person declined or did not answer, and the assistant does not try again another
    /// way then. Work that failed to start is a failure, not their refusal.
    #[test]
    fn a_failed_delegation_ends_with_the_error_code() {
        use runwick_core::api::collab::ReqStatus;
        assert_eq!(delegated(ReqStatus::Failed), exit::ERROR);
        for status in [
            ReqStatus::Queued,
            ReqStatus::Delivered,
            ReqStatus::Running,
            ReqStatus::NeedsInput,
            ReqStatus::Done,
            ReqStatus::Cancelled,
            ReqStatus::Uncertain,
        ] {
            assert_eq!(delegated(status), exit::OK, "{status:?}");
        }
    }

    /// The `runwick ctl …` that the host's texts name, so that none is a dead end for the assistant.
    fn named_in_host_sources() -> Vec<(String, Vec<String>)> {
        fn files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    files(&path, out);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    out.push(path);
                }
            }
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../runwick-host/src");
        let mut paths = Vec::new();
        files(&root, &mut paths);
        assert!(paths.len() > 10, "the host sources were not found at {}", root.display());
        let mut found = Vec::new();
        for path in paths {
            let text = std::fs::read_to_string(&path).unwrap();
            for (at, _) in text.match_indices("runwick ctl ") {
                // The words that follow, up to two: lowercase letters and dashes. A word that runs
                // into other text (`wait로`) is the last one; one that runs into a name char is no word.
                let mut words: Vec<String> = Vec::new();
                for w in text[at + "runwick ctl ".len()..].split(' ').take(2) {
                    let word: String = w.chars().take_while(|c| c.is_ascii_lowercase() || *c == '-').collect();
                    let rest = &w[word.len()..];
                    let runs_on = rest.chars().next().is_some_and(|c| c.is_ascii_alphanumeric() || "_{}$".contains(c));
                    if word.is_empty() || runs_on {
                        break;
                    }
                    words.push(word);
                    if !rest.is_empty() {
                        break;
                    }
                }
                if !words.is_empty() {
                    found.push((path.display().to_string(), words));
                }
            }
        }
        found
    }

    #[test]
    fn every_command_the_host_names_exists() {
        let ctl = Cli::command().find_subcommand("ctl").unwrap().clone();
        let named = named_in_host_sources();
        assert!(named.iter().any(|(_, w)| w[0] == "delegate"), "the scan found nothing: {named:?}");
        assert!(named.iter().any(|(_, w)| w[0] == "session" && w.get(1).is_some_and(|x| x == "start")), "{named:?}");
        for (file, words) in named {
            let first = &words[0];
            if first.starts_with('-') {
                continue; // `runwick ctl --help`
            }
            let cmd =
                ctl.find_subcommand(first).unwrap_or_else(|| panic!("`runwick ctl {first}` ({file}) does not exist"));
            if cmd.has_subcommands()
                && let Some(second) = words.get(1)
            {
                assert!(
                    cmd.find_subcommand(second).is_some(),
                    "`runwick ctl {first} {second}` ({file}) does not exist"
                );
            }
        }
    }

    #[test]
    fn the_read_only_commands_with_standing_permission_exist() {
        let ctl = Cli::command().find_subcommand("ctl").unwrap().clone();
        for name in runwick_host::assistant::CTL_COMMANDS {
            assert!(ctl.find_subcommand(name).is_some(), "{name}");
        }
        for name in ["workspaces", "notes"] {
            assert!(runwick_host::assistant::CTL_COMMANDS.contains(&name), "{name} only reads");
        }
    }
}
