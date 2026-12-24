//! In-memory runtime state of one session on this host.

use super::run::Run;
use super::screens::Screen;
use super::term::{ContentScanner, Size};
use crate::host::{Bus, Client, ClientId};
use runwick_core::Ts;
use runwick_core::api::sessions::{Attention, AttentionKind, Phase, SessionId, SessionLive, StartErrorKind, Tool};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Output within this window counts as busy.
pub const BUSY_WINDOW: Duration = Duration::from_secs(2);

pub struct Rt {
    pub id: SessionId,
    pub tool: Tool,
    st: Mutex<RtState>,
}

impl Rt {
    pub fn new(id: SessionId, tool: Tool, size: Size) -> Self {
        Self { id, tool, st: Mutex::new(RtState::new(id, size)) }
    }

    /// Whether a question for the person is on the screen right now. `RtState::attention` says the
    /// same a moment later.
    pub fn asks(&self, st: &RtState) -> bool {
        super::attention::detect(self.tool, &st.screen.model().screen_lines(), st.screen.model().cursor_row()).is_some()
    }

    /// The state lock. Held briefly; the PTY reader takes it for every chunk of output.
    pub fn lock(&self) -> MutexGuard<'_, RtState> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub struct Attachment {
    pub client: Arc<Client>,
    pub interactive: bool,
    /// The run this attachment can write to. A legacy connection stays bound to its first run.
    pub input_run: Option<runwick_core::api::sessions::RunIdentity>,
    pub observed: bool,
    /// The client shows this session to the person right now.
    pub viewing: bool,
}

pub struct RtState {
    pub(super) screen: Screen,
    /// Last run whose PTY reader has reached EOF, including any trailing output after exit.
    pub drained_run: u64,
    pub scanner: ContentScanner,
    pub run: Option<Run>,
    /// The chat of the last run that was one; only a terminal run ends it.
    pub chat: Option<crate::chat::Chat>,
    /// Increments per run; output and exit of an older run are ignored.
    pub run_seq: u64,
    pub last_run: Option<runwick_core::api::sessions::RunIdentity>,
    pub phase: Phase,
    pub ever_ran: bool,
    pub exit_code: Option<i32>,
    pub error: Option<(StartErrorKind, String)>,
    pub resume_requested: bool,
    pub end_record_error: Option<String>,
    /// Holds the restored screen and the launch until the durable start is settled.
    pub launch_pending: bool,
    pub attached: Vec<Attachment>,
    pub owner: Option<ClientId>,
    pub unread: bool,
    /// Prompt recognised on the screen (approval, trust/login).
    pub attention: Option<Attention>,
    /// Since when an agent's input prompt is on the screen (`attention::ready_for_input`).
    pub input_prompt_since: Option<Instant>,
    /// Processes still alive after the run was stopped (see `stop`).
    pub leftovers: Vec<String>,
    pub(super) leftover_processes: Vec<super::pty::Proc>,
    /// Bell rung while nobody was viewing.
    pub bell_at: Option<Ts>,
    /// Printable output (not just cursor or mode traffic).
    pub last_output: Option<Instant>,
    pub last_output_at: Option<Ts>,
    pub last_input: Option<Instant>,
    /// When a client last sent input other than a lone focus report ([`focus_report`]): what
    /// Enter after a paste of the host must not follow.
    pub last_input_but_focus: Option<Instant>,
    /// This run received input from a person or a delegated request (not terminal replies).
    pub has_input: bool,
    /// Text stands in the input line, not sent with Enter: the person's, or a paste of the host
    /// that got no Enter (see [`typed_line_after`]). A new run starts with an empty line.
    pub typed_line: bool,
    pub screen_dirty: bool,
    pub last_scan: Option<Instant>,
    /// Title from the program, applied once stable.
    pub pending_title: Option<(Option<String>, Instant)>,
    pub last_touch: Option<Instant>,
    pub emitted: Option<SessionLive>,
    pub last_emit: Option<Instant>,
}

impl RtState {
    fn new(id: SessionId, size: Size) -> Self {
        Self {
            screen: Screen::new(id, size),
            drained_run: 0,
            scanner: ContentScanner::default(),
            run: None,
            chat: None,
            run_seq: 0,
            last_run: None,
            phase: Phase::NotRunning,
            ever_ran: false,
            exit_code: None,
            error: None,
            resume_requested: false,
            end_record_error: None,
            launch_pending: false,
            attached: Vec::new(),
            owner: None,
            unread: false,
            attention: None,
            input_prompt_since: None,
            leftovers: Vec::new(),
            leftover_processes: Vec::new(),
            bell_at: None,
            last_output: None,
            last_output_at: None,
            last_input: None,
            last_input_but_focus: None,
            has_input: false,
            typed_line: false,
            screen_dirty: false,
            last_scan: None,
            pending_title: None,
            last_touch: None,
            emitted: None,
            last_emit: None,
        }
    }

    pub(super) fn release_screen(&mut self) {
        if !self.launch_pending && self.run.is_none() && self.attached.is_empty() && self.drained_run == self.run_seq {
            self.screen.release_if_recoverable(self.run_seq == 0);
        }
    }

    pub fn anyone_viewing(&self) -> bool {
        self.attached.iter().any(|a| a.viewing)
    }

    /// Keep startup output quiet until input has actually reached a running session.
    pub fn send_input(&mut self, data: Vec<u8>) -> bool {
        if data.is_empty()
            || self.run.as_ref().is_none_or(|run| run.input.send(super::draft::Input::Bytes(data)).is_err())
        {
            return false;
        }
        self.has_input = true;
        true
    }

    /// The program tells a paste from typed keys, so that all of it arrives as one input.
    pub fn brackets_pastes(&self) -> bool {
        self.screen.model().mode().contains(alacritty_terminal::term::TermMode::BRACKETED_PASTE)
    }

    pub fn attachment(&self, client: ClientId) -> Option<&Attachment> {
        self.attached.iter().find(|a| a.client.id == client)
    }

    pub fn attachment_mut(&mut self, client: ClientId) -> Option<&mut Attachment> {
        self.attached.iter_mut().find(|a| a.client.id == client)
    }

    /// Whether `client` may type into and resize this session: it holds input, or nobody does
    /// and it is attached interactively.
    pub fn may_control(&self, client: ClientId) -> bool {
        match self.owner {
            Some(o) => o == client,
            None => self.attachment(client).is_some_and(|a| a.interactive),
        }
    }

    /// The chat, while its run is there. Such a run has no terminal input: whatever is written to
    /// it has to be one of its messages.
    pub fn chatting(&self) -> Option<&crate::chat::Chat> {
        self.chat.as_ref().filter(|_| self.run.as_ref().is_some_and(|r| r.chat))
    }

    pub fn busy(&self, now: Instant) -> bool {
        if let Some(chat) = self.chatting() {
            return chat.working();
        }
        self.run.is_some()
            && self.last_output.is_some_and(|t| now.duration_since(t) < BUSY_WINDOW)
            && !self.at_first_prompt(now)
    }

    /// An agent CLI waits at its input prompt and nobody has asked it anything in this run: what it
    /// still prints is its start screen (Claude Code 2.1.358 lets it snow there for over a minute).
    pub fn at_first_prompt(&self, now: Instant) -> bool {
        self.run.is_some()
            && !self.has_input
            && self.input_prompt_since.is_some_and(|t| now.duration_since(t) >= BUSY_WINDOW)
    }

    pub fn set_input_prompt(&mut self, shown: bool, now: Instant) {
        self.input_prompt_since = shown.then(|| self.input_prompt_since.unwrap_or(now));
    }

    /// The runtime state has been used for a run (or a failed start) on this host.
    pub fn has_runtime(&self) -> bool {
        self.ever_ran || self.error.is_some()
    }

    /// Includes the waiter's final screen and record writes after it released the PTY.
    pub fn run_active(&self) -> bool {
        self.run.is_some()
            || self.launch_pending
            || self.end_record_error.is_some()
            || matches!(self.phase, Phase::Starting | Phase::Running)
    }

    pub fn live(&self, id: SessionId, bus: &Bus, now: Instant) -> SessionLive {
        let size = self.screen.size();
        let attention = self.attention.clone().or_else(|| {
            self.bell_at
                .map(|since| Attention { kind: AttentionKind::Notify, text: "알림이 울렸어요".into(), since })
        });
        SessionLive {
            id,
            last_run: self.last_run,
            exit_record_pending: self.end_record_error.is_some(),
            run: self.run.as_ref().map(|r| r.identity),
            phase: self.phase,
            busy: self.busy(now),
            attention,
            last_output_at: self.last_output_at,
            cols: size.cols,
            rows: size.rows,
            pid: self.run.as_ref().map(|r| r.pid),
            input_owner: self.owner.map(|o| bus.get(o).map(|c| c.label()).unwrap_or_else(|| format!("client-{o}"))),
            unread: self.unread,
            error: self.end_record_error.clone().or_else(|| self.error.as_ref().map(|e| e.1.clone())),
            error_kind: self.error.as_ref().map(|e| e.0),
            retry_resume: self.error.as_ref().map(|_| self.resume_requested),
            input_owner_client: self.owner,
            // A job the shell started holds the terminal (it may print nothing for a long time).
            foreground_job: self
                .run
                .as_ref()
                .filter(|r| !r.chat)
                .and_then(|r| super::pty::foreground_group(&r.master).map(|g| g != r.pid))
                .unwrap_or(false),
            input_prompt: self.run.is_some() && self.input_prompt_since.is_some(),
            leftovers: self.leftovers.clone(),
        }
    }
}

/// Whether a line typed by the person is still unsent after `data`, given `before`. Enter,
/// Ctrl-C, Ctrl-D and Ctrl-U end it; printable text or a paste starts one; other keys (arrows
/// and other escape sequences) leave it as it was.
pub fn typed_line_after(before: bool, data: &[u8]) -> bool {
    let ends = |b: &u8| matches!(b, b'\r' | b'\n' | 0x03 | 0x04 | 0x15);
    let (mut state, rest) = match data.iter().rposition(ends) {
        Some(i) => (false, &data[i + 1..]),
        None => (before, data),
    };
    // A bracketed paste, or printable text that isn't an escape sequence (arrows etc.), leaves
    // something on the line.
    let pasted = rest.starts_with(b"\x1b[200~");
    let typed = !rest.starts_with(b"\x1b") && rest.iter().any(|b| *b >= 0x20 && *b != 0x7f);
    if pasted || typed {
        state = true;
    }
    state
}

/// Whether `data` is a focus-in or focus-out report (`ESC [ I`, `ESC [ O`, DECSET 1004) and
/// nothing else: the terminal says it gained or lost focus, which changes nothing in the program's
/// input line. A window sends at most one in an input; anything more with it is other input.
pub fn focus_report(data: &[u8]) -> bool {
    matches!(data, b"\x1b[I" | b"\x1b[O")
}

#[cfg(test)]
mod typed_line_tests {
    use super::typed_line_after;

    #[test]
    fn an_unsent_line_is_tracked_until_enter() {
        assert!(typed_line_after(false, b"fix the"));
        assert!(typed_line_after(true, b"\x1b[D"), "arrows keep it");
        assert!(!typed_line_after(true, b"\r"));
        assert!(!typed_line_after(true, b"\x15"), "Ctrl-U clears the line");
        assert!(!typed_line_after(true, b"\x04"), "Ctrl-D ends it");
        assert!(typed_line_after(false, "\x1b[200~붙여넣기\x1b[201~".as_bytes()));
        assert!(!typed_line_after(false, b"1\r"), "an answered prompt");
        assert!(typed_line_after(false, b"ok\rnext"), "text after Enter starts a new line");
        assert!(!typed_line_after(false, b"\x1b"));
    }

    #[test]
    fn only_a_lone_focus_report_is_one() {
        use super::focus_report;
        assert!(focus_report(b"\x1b[I") && focus_report(b"\x1b[O"));
        for other in [
            &b"\x1b[I\x1b[O"[..],
            b"\x1b[Ix",
            b"x\x1b[O",
            b"\x1b[I\x1b[<0;10;5M",
            b"\x1b[<0;10;5M",
            b"\x1b[M !!",
            b"\x1b[",
            b"\x1bOI",
            b"",
        ] {
            assert!(!focus_report(other), "{other:?}");
        }
    }
}
