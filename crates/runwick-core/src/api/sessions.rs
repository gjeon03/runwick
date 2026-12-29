//! Sessions: one CLI conversation (Claude, Codex) or a plain shell, run by the host in a PTY.
//!
//! The host keeps the process and its screen state; clients attach to receive output frames.
//! `sessions.attach` first streams a snapshot that begins with a full terminal reset (RIS) and
//! then live output, so a client can always rebuild its screen from a fresh terminal.

use crate::Ts;
use crate::api::projects::{ProjectId, WorkspaceId};
use crate::method;
use crate::rpc::topic;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub type SessionId = Uuid;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Tool {
    Claude,
    Codex,
    Shell,
}

impl Tool {
    pub const ALL: [Tool; 3] = [Tool::Claude, Tool::Codex, Tool::Shell];

    pub fn label(self) -> &'static str {
        match self {
            Tool::Claude => "Claude Code",
            Tool::Codex => "Codex",
            Tool::Shell => "셸",
        }
    }

    /// Whether the tool keeps a conversation that can be resumed by id.
    pub fn is_agent(self) -> bool {
        !matches!(self, Tool::Shell)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Session {
    pub id: SessionId,
    pub project_id: ProjectId,
    pub workspace_id: WorkspaceId,
    pub title: String,
    /// The user renamed it; automatic titles must not overwrite it.
    pub title_user_set: bool,
    pub tool: Tool,
    /// Conversation id known to the provider CLI (Claude session UUID, Codex thread id).
    pub provider_conv_id: Option<String>,
    /// Set when another session delegated work to this one.
    pub parent_id: Option<SessionId>,
    /// Earlier conversation explicitly handed to this new session.
    #[serde(default)]
    pub source_session_id: Option<SessionId>,
    /// Role shown for delegated sessions, e.g. "회귀 검토".
    pub role: Option<String>,
    pub cwd: String,
    pub created_at: Ts,
    pub last_active_at: Option<Ts>,
    pub ended_at: Option<Ts>,
    pub exit_code: Option<i32>,
    /// Tab closed: hidden from tabs but the run and records continue.
    pub hidden: bool,
    /// Removed from the sidebar list (records stay searchable).
    pub archived: bool,
    /// Version of the global environment the current run started with.
    pub env_version: u64,
    /// The run was alive when the host last stopped (for example a reboot). Offered for resume;
    /// never started again automatically.
    #[serde(default)]
    pub interrupted: bool,
    /// It ran when the host last went away and its conversation goes on by itself when the session
    /// is shown: a CLI the person started, with nothing of the run left alive.
    #[serde(default)]
    pub continues: bool,
    /// Computer this record was synced from (GitHub sync); `None` for this computer's own
    /// sessions. A synced record is read-only here: it is never run or resumed.
    #[serde(default)]
    pub origin_device: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Starting,
    Running,
    /// The process ended while the host was running; output stays readable.
    Exited,
    /// Only the record exists (for example after a reboot). Can be resumed if supported.
    NotRunning,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AttentionKind {
    /// The CLI shows a permission/approval prompt we recognised.
    Approval,
    /// The CLI asks for login or trust.
    Auth,
    /// The CLI rang the bell or sent a notification while not focused.
    Notify,
    /// The CLI shows a numbered menu we do not otherwise know (Codex's "Update available"
    /// choice, …): the person picks an option on the CLI's screen.
    Choice,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Attention {
    pub kind: AttentionKind,
    /// The prompt line we recognised, shown as-is.
    pub text: String,
    pub since: Ts,
}

/// Identifies one launch even when a host restarts and session sequence numbers start over.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct RunIdentity {
    pub instance: Uuid,
    pub seq: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendDraft {
    pub id: SessionId,
    pub run: RunIdentity,
    pub attempt: Uuid,
    pub text: DraftInput,
}

/// A string from an older window represents explicit keys. Pasted spans carry their own
/// wire type so a host that only accepts strings cannot accidentally execute them as keys.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum DraftInput {
    Keys(String),
    Mixed { parts: Vec<DraftPart>, confirm_lines: bool },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DraftPart {
    Keys(String),
    Paste(String),
}

impl From<&str> for DraftInput {
    fn from(text: &str) -> Self {
        Self::Keys(text.to_owned())
    }
}

impl DraftInput {
    /// Prepare the entire write before any key reaches the PTY.
    pub fn encode(&self, bracketed: bool) -> Result<Vec<u8>, DraftDelivery> {
        let mut bytes = Vec::new();
        match self {
            Self::Keys(t) => bytes = t.replace('\n', "\r").into_bytes(),
            Self::Mixed { parts, confirm_lines } => {
                for part in parts {
                    match part {
                        DraftPart::Keys(t) => bytes.extend(t.replace('\n', "\r").bytes()),
                        DraftPart::Paste(t) => {
                            if !confirm_lines && paste_needs_confirm(t, bracketed) {
                                return Err(DraftDelivery::ConfirmPaste);
                            }
                            bytes.extend(paste_bytes(t, bracketed));
                        }
                    }
                }
            }
        }
        if bytes.is_empty() {
            return Err(DraftDelivery::Rejected("초안이 비어 있어요.".into()));
        }
        Ok(bytes)
    }
}

pub fn paste_needs_confirm(text: &str, bracketed: bool) -> bool {
    !bracketed && text.contains(['\n', '\r'])
}

pub fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    // A pasted ESC or 8-bit CSI must not end the bracketed input early.
    let clean: String = text.chars().filter(|c| *c != '\x1b' && *c != '\u{9b}').collect();
    if bracketed {
        format!("\x1b[200~{clean}\x1b[201~").into_bytes()
    } else {
        clean.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DraftDelivery {
    Written,
    /// The current terminal would execute pasted line breaks. Nothing has been written.
    ConfirmPaste,
    /// No bytes from this attempt reached the PTY.
    Rejected(String),
    /// Some bytes may already be in the terminal.
    Uncertain,
}

/// Runtime state that changes often. Sent in `session.live` events.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionLive {
    pub id: SessionId,
    /// Last launch witnessed on this host, retained when its PTY is gone.
    #[serde(default)]
    pub last_run: Option<RunIdentity>,
    #[serde(default)]
    pub exit_record_pending: bool,
    #[serde(default)]
    pub run: Option<RunIdentity>,
    pub phase: Phase,
    /// Output observed within the last few seconds.
    pub busy: bool,
    pub attention: Option<Attention>,
    pub last_output_at: Option<Ts>,
    pub cols: u16,
    pub rows: u16,
    pub pid: Option<u32>,
    /// Label of the client that currently holds keyboard input, if any.
    pub input_owner: Option<String>,
    /// New output arrived since a client last marked it read.
    pub unread: bool,
    /// Last line of a failure to start (missing CLI, bad folder), for display.
    #[serde(default)]
    pub error: Option<String>,
    /// Why the run could not start, so clients can tell "CLI not installed" from app errors.
    #[serde(default)]
    pub error_kind: Option<StartErrorKind>,
    /// Whether the failed attempt requested the original provider conversation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_resume: Option<bool>,
    /// Host connection id of the client holding keyboard input (compare with
    /// `HostInfo::client_id` to know whether this client owns it).
    #[serde(default)]
    pub input_owner_client: Option<u64>,
    /// Shells: a program other than the shell runs in the foreground (possibly silently).
    #[serde(default)]
    pub foreground_job: bool,
    /// Agents: their own input prompt is on the screen and no dialog asks for a choice (the
    /// same check that decides when a delegated instruction can be typed in).
    #[serde(default)]
    pub input_prompt: bool,
    /// Processes of the run still alive after it was stopped ("name (pid N)"). Stopping did
    /// not succeed while this is not empty.
    #[serde(default)]
    pub leftovers: Vec<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StartErrorKind {
    /// The CLI binary is not on the login PATH.
    NotInstalled,
    /// The workspace folder does not exist or cannot be entered.
    FolderMissing,
    /// The record cannot be resumed (for example no saved conversation id).
    NotResumable,
    /// Starting the process failed for another reason (see `error`).
    SpawnFailed,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SurvivingRun {
    pub pid: u32,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionInfo {
    pub session: Session,
    /// None when the host has no runtime state (record only).
    pub live: Option<SessionLive>,
    /// A verified process from another host instance still runs on this computer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surviving_run: Option<SurvivingRun>,
    /// Stored messages exist, including history imported without a provider conversation id.
    #[serde(default)]
    pub has_messages: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Continuation {
    Resume,
    Handoff,
}

impl SessionInfo {
    /// Shared by session menus, the failure banner and the host's handoff preflight.
    /// `live` may be newer than the queried record (from a live event).
    pub fn continuation(&self, live: Option<&SessionLive>) -> Option<Continuation> {
        if self.surviving_run.is_some()
            || !self.session.tool.is_agent()
            || live.is_some_and(|l| matches!(l.phase, Phase::Starting | Phase::Running))
        {
            return None;
        }
        let cannot_resume = self.session.provider_conv_id.as_deref().is_none_or(str::is_empty)
            || live.is_some_and(|l| l.error_kind == Some(StartErrorKind::NotResumable));
        if cannot_resume {
            self.has_messages.then_some(Continuation::Handoff)
        } else {
            self.session.origin_device.is_none().then_some(Continuation::Resume)
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandoffSession {
    pub id: SessionId,
    pub cols: u16,
    pub rows: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SessionQuery {
    /// Limit to running, interrupted or attention-worthy sessions, plus the listed
    /// collaboration participants. Omit to browse every session in scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity_for: Option<Vec<SessionId>>,
    #[serde(default)]
    pub project_id: Option<ProjectId>,
    #[serde(default)]
    pub workspace_id: Option<WorkspaceId>,
    #[serde(default)]
    pub include_hidden: bool,
    #[serde(default)]
    pub include_archived: bool,
}

/// Continue in the database's original (creation time, UUID) order.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionListCursor {
    pub after: SessionId,
    pub revision: Uuid,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SessionListRequest {
    pub query: SessionQuery,
    #[serde(default)]
    pub cursor: Option<SessionListCursor>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionListPage {
    pub rows: Vec<SessionInfo>,
    pub next: Option<SessionListCursor>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StartSession {
    pub workspace_id: WorkspaceId,
    pub tool: Tool,
    #[serde(default)]
    pub title: Option<String>,
    /// First message given to an agent CLI on start.
    #[serde(default)]
    pub initial_prompt: Option<String>,
    #[serde(default)]
    pub parent_id: Option<SessionId>,
    #[serde(default)]
    pub role: Option<String>,
    pub cols: u16,
    pub rows: u16,
    /// Run an agent CLI as a chat instead of in a terminal. A worker (`parent_id`) and a shell
    /// always get their terminal.
    #[serde(default)]
    pub chat: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Attach {
    pub id: SessionId,
    pub cols: u16,
    pub rows: u16,
    /// Interactive attaches resize the PTY and may send input.
    pub interactive: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Resize {
    pub id: SessionId,
    pub cols: u16,
    pub rows: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Stop {
    pub id: SessionId,
    /// Kill immediately instead of hang-up then kill after a grace period.
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloseIdleShell {
    pub id: SessionId,
    pub run: RunIdentity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloseShellResult {
    Stopped,
    Confirm,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Restart {
    pub id: SessionId,
    /// Resume the same provider conversation (`claude --resume`, `codex resume`).
    /// Shells always start a new process.
    pub resume: bool,
    pub cols: u16,
    pub rows: u16,
}

/// What the requester saw before authorizing a replacement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExpectedRun {
    Running(RunIdentity),
    Ended { ended_at: Option<Ts>, last_run: Option<RunIdentity> },
}

impl ExpectedRun {
    pub fn ended(info: &SessionInfo) -> Self {
        Self::Ended { ended_at: info.session.ended_at, last_run: info.live.as_ref().and_then(|l| l.last_run) }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestartObserved {
    pub restart: Restart,
    pub expected: ExpectedRun,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StopObserved {
    pub stop: Stop,
    pub run: RunIdentity,
    #[serde(default)]
    pub after: AfterStop,
}

/// Follow-up to a confirmed stop, while the same session change is still held.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AfterStop {
    #[default]
    Keep,
    Hide,
    Archive,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SessionUpdate {
    pub id: SessionId,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub hidden: Option<bool>,
    #[serde(default)]
    pub archived: Option<bool>,
    #[serde(default)]
    pub mark_read: bool,
    /// Dismiss the "was running before the restart" offer without resuming.
    #[serde(default)]
    pub clear_interrupted: bool,
}

/// Whether a client is showing this session to the person right now (tab visible and window
/// focused). Unread output and bell notifications are only raised while nobody is viewing.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct View {
    pub id: SessionId,
    pub viewing: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScreenQuery {
    pub id: SessionId,
    /// Include up to this many scrollback lines above the screen.
    #[serde(default)]
    pub scrollback: usize,
}

method!(SessionsList, "sessions.list", SessionQuery => Vec<SessionInfo>, [topic::SESSIONS]);
method!(SessionsListPage, "sessions.list_page", SessionListRequest => SessionListPage, [topic::SESSIONS]);
method!(SessionsGet, "sessions.get", crate::api::projects::ById => SessionInfo, [topic::SESSIONS]);
method!(SessionsStart, "sessions.start", StartSession => SessionInfo);
method!(SessionsHandoff, "sessions.handoff", HandoffSession => SessionInfo);
method!(SessionsAttach, "sessions.attach", Attach => SessionLive);
method!(SessionsAttachObserved, "sessions.attach_observed", Attach => SessionLive);
method!(SessionsSendDraft, "sessions.send_draft", SendDraft => DraftDelivery);
method!(SessionsDetach, "sessions.detach", crate::api::projects::ById => ());
method!(SessionsResize, "sessions.resize", Resize => ());
method!(SessionsStop, "sessions.stop", Stop => ());
method!(SessionsCloseIdleShell, "sessions.close_idle_shell", CloseIdleShell => CloseShellResult);
method!(SessionsRestart, "sessions.restart", Restart => SessionInfo);
method!(SessionsRestartObserved, "sessions.restart_observed", RestartObserved => SessionInfo);
method!(SessionsStopObserved, "sessions.stop_observed", StopObserved => ());
method!(SessionsUpdate, "sessions.update", SessionUpdate => Session);
method!(SessionsTakeInput, "sessions.take_input", crate::api::projects::ById => ());
method!(SessionsView, "sessions.view", View => ());
// Plain text of the current screen (and optional scrollback), for previews and agents.
method!(SessionsScreenText, "sessions.screen_text", ScreenQuery => String);

/// Event topic carrying a [`SessionLive`] whenever runtime state changes.
pub const EVENT_LIVE: &str = "session.live";

/// Default terminal colors. The GUI renders with them and the host answers color queries
/// (OSC 4/10/11/12) with them, so CLIs that adapt to the background see what is drawn.
pub mod palette {
    /// ANSI 0–15, tuned for the Graphite Wick terminal ground.
    pub const ANSI: [u32; 16] = [
        0x2A2B31, // black
        0xFF7B86, // red
        0x5AD6A4, // green
        0xF2C66D, // yellow
        0x74B7FF, // blue
        0xBBA2FF, // magenta
        0x7CCFE6, // cyan
        0xD6D7DC, // white
        0x6F7078, // bright black
        0xFF9C9C, // bright red
        0x7EE0A8, // bright green
        0xFFD98A, // bright yellow
        0x9CCBFF, // bright blue
        0xCDA8F5, // bright magenta
        0xA4E2F2, // bright cyan
        0xEDEDF0, // bright white
    ];
    pub const FOREGROUND: u32 = 0xD6D7DC;
    pub const BACKGROUND: u32 = 0x0B0C0E;
    pub const CURSOR: u32 = 0xEDEDF0;

    /// The colors of a terminal that a program did not choose itself.
    #[derive(Debug, PartialEq)]
    pub struct Scheme {
        pub ansi: [u32; 16],
        pub foreground: u32,
        pub background: u32,
        pub cursor: u32,
    }

    pub static DARK: Scheme = Scheme { ansi: ANSI, foreground: FOREGROUND, background: BACKGROUND, cursor: CURSOR };

    /// On a white ground; each color can be read there.
    pub static LIGHT: Scheme = Scheme {
        ansi: [
            0x2C2D33, 0xBE2D3C, 0x0C7049, 0x7F5900, 0x1A65B5, 0x6A48C4, 0x0B6B80, 0x5E5F69, 0x6B6C76, 0xA32633,
            0x0A5F3E, 0x6B4B00, 0x14508F, 0x5636A8, 0x095A6C, 0x17181C,
        ],
        foreground: 0x2C2D33,
        background: 0xFFFFFF,
        cursor: 0x17181C,
    };

    /// xterm 256-color palette entry as 0xRRGGBB.
    pub fn indexed(i: u8, scheme: &Scheme) -> u32 {
        match i {
            0..=15 => scheme.ansi[i as usize],
            16..=231 => {
                let i = i - 16;
                let level = |v: u8| if v == 0 { 0u32 } else { 55 + 40 * v as u32 };
                (level(i / 36) << 16) | (level((i / 6) % 6) << 8) | level(i % 6)
            }
            _ => {
                let v = 8 + 10 * (i as u32 - 232);
                (v << 16) | (v << 8) | v
            }
        }
    }

    pub fn rgb(c: u32) -> (u8, u8, u8) {
        ((c >> 16) as u8, (c >> 8) as u8, c as u8)
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn cube_and_grey_ramp_match_xterm() {
            assert_eq!(super::indexed(16, &super::DARK), 0x000000);
            assert_eq!(super::indexed(196, &super::DARK), 0xFF0000);
            assert_eq!(super::indexed(231, &super::DARK), 0xFFFFFF);
            assert_eq!(super::indexed(232, &super::DARK), 0x080808);
            assert_eq!(super::indexed(255, &super::DARK), 0xEEEEEE);
        }
    }
}
