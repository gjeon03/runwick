//! `runwick` opens the app. `runwick host` runs the background host that keeps CLI runs alive.
//! Inside a Runwick terminal, `runwick delegate|workers|wait|result|send|report|status` let an
//! agent CLI hand work to other CLIs (see `agent`). `runwick menubar` keeps Runwick in the macOS
//! menu bar while the window is closed (see `menubar`). `runwick import`, in an ordinary terminal's
//! CLI, asks to continue that conversation in Runwick (see `import`).

mod agent;
mod ctl;
mod import;
#[cfg(feature = "window")]
mod menubar;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "runwick", version, about = "Runwick — AI CLI 작업실")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
    /// Open the window showing this first: activity, quit or session:<id> (used by the menu bar).
    #[arg(long, value_name = "WHAT", hide = true)]
    open: Option<String>,
}

#[derive(Subcommand)]
enum Command {
    /// Run the host that keeps CLI runs alive (started automatically by the app).
    Host {
        /// Detach from the terminal (used when the app starts the host).
        #[arg(long)]
        daemon: bool,
        /// Relay the host protocol over stdin/stdout (used over SSH by another computer).
        #[arg(long)]
        stdio: bool,
    },
    #[cfg(feature = "window")]
    /// Show running work in the macOS menu bar while the window is closed (started by the app).
    Menubar(menubar::MenubarArgs),
    /// Runwick 비서가 Runwick을 다루는 명령 / How the Runwick assistant operates Runwick (assistant only)
    #[command(after_help = ctl::CODES)]
    Ctl {
        #[command(subcommand)]
        cmd: ctl::CtlCommand,
    },
    /// 터미널의 이 대화를 Runwick에서 이어서 하기 / Continue this terminal conversation in Runwick
    Import,
    #[command(flatten)]
    Agent(agent::AgentCommand),
}

fn main() -> anyhow::Result<()> {
    // Older macOS versions pass a process serial number to apps started from Finder.
    let cli = Cli::parse_from(std::env::args_os().filter(|a| !a.to_string_lossy().starts_with("-psn_")));
    let exe = std::env::current_exe()?;
    match cli.command {
        #[cfg(not(feature = "window"))]
        None => {
            eprintln!(
                "이 Runwick에는 창이 없어요. 다른 컴퓨터의 Runwick에서 ‘기기 추가’로 연결해 주세요.\n\
                 This Runwick has no window. Connect from Runwick on another computer (add a device)."
            );
            std::process::exit(2)
        }
        #[cfg(feature = "window")]
        None => {
            if let Some(what) = cli.open.as_deref() {
                match runwick_app::presence::OpenRequest::parse(what) {
                    Some(req) => runwick_app::presence::request_open(req),
                    None => eprintln!("--open: 알 수 없는 값이에요 ({what})"),
                }
            }
            runwick_app::run(runwick_app::Options { exe })
        }
        Some(Command::Host { stdio: true, .. }) => runwick_host::bridge::run_stdio(&exe),
        Some(Command::Host { daemon, .. }) => {
            if daemon {
                runwick_host::bridge::daemonize();
            }
            runwick_host::run()
        }
        #[cfg(feature = "window")]
        Some(Command::Menubar(args)) => menubar::run(&exe, args),
        Some(Command::Ctl { cmd }) => std::process::exit(ctl::run(cmd)),
        Some(Command::Import) => std::process::exit(import::run()),
        Some(Command::Agent(cmd)) => std::process::exit(agent::run(cmd)),
    }
}
