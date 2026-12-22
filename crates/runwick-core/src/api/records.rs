//! Conversation records: messages collected from the CLIs' own transcript files (no AI), the
//! keyword index over them, pins, and reading a message with its surrounding context.
//!
//! - Claude Code: `~/.claude/projects/<cwd>/<session uuid>.jsonl`; Codex: the rollout file of the
//!   discovered thread. The host tails a session's file while its run is alive and catches up
//!   at host start and when the run ends. Each session's collection state is visible
//!   ([`CaptureStatus`]); collection never blocks the CLI.
//! - Search uses a trigram index, so Korean and code substrings match; queries shorter than
//!   three characters scan instead.
//! - A pin keeps a snapshot of the pinned text. Removing a pin never removes the message, and a
//!   pin stays readable when its source is gone ("원문 연결 불가").

use crate::Ts;
use crate::api::projects::{ById, ProjectId, WorkspaceId};
use crate::api::sessions::{SessionId, Tool};
use crate::method;
use crate::rpc::topic;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub type MessageId = Uuid;
pub type PinId = Uuid;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// What the person typed (or a slash command they ran).
    User,
    /// The agent's answer text.
    Assistant,
    /// A tool call or a short summary of its result ("도구 사용: Bash").
    Tool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Message {
    pub id: MessageId,
    pub session_id: SessionId,
    pub project_id: ProjectId,
    pub workspace_id: WorkspaceId,
    pub role: Role,
    pub text: String,
    /// When the CLI wrote the message.
    pub at: Ts,
    /// When the host collected it.
    pub collected_at: Ts,
    /// Order inside the session (transcript order).
    pub seq: i64,
    /// Written by a sub-agent inside the CLI (Claude sidechain).
    #[serde(default)]
    pub sidechain: bool,
    /// Tool name for [`Role::Tool`] rows.
    #[serde(default)]
    pub tool_name: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CaptureState {
    /// The run is alive and its transcript is being followed.
    Collecting,
    /// Everything written so far has been collected.
    UpToDate,
    /// The CLI has not written (or no longer has) a transcript file.
    NoFile,
    /// Waiting for the conversation id (Codex reports it once the first message is sent).
    WaitingForId,
    /// Shells have no conversation transcript.
    NotApplicable,
    /// Reading or storing failed; see `last_error`.
    Error,
}

impl CaptureState {
    pub fn label(self) -> &'static str {
        match self {
            CaptureState::Collecting => "수집 중",
            CaptureState::UpToDate => "최신",
            CaptureState::NoFile => "기록 파일 없음",
            CaptureState::WaitingForId => "대화 ID 확인 전",
            CaptureState::NotApplicable => "대화 기록 없음",
            CaptureState::Error => "오류",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CaptureStatus {
    pub session_id: SessionId,
    pub state: CaptureState,
    #[serde(default)]
    pub last_error: Option<String>,
    /// Last time new messages were stored.
    #[serde(default)]
    pub last_collected_at: Option<Ts>,
    /// Last time the transcript was read without error.
    #[serde(default)]
    pub last_checked_at: Option<Ts>,
    pub message_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct StatusQuery {
    #[serde(default)]
    pub project_id: Option<ProjectId>,
    #[serde(default)]
    pub session_id: Option<SessionId>,
}

/// Where to search. Always shown to the person as text.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, Default)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Scope {
    Session {
        id: SessionId,
    },
    Project {
        id: ProjectId,
    },
    #[default]
    All,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct SearchQuery {
    /// Words are matched as substrings (all must appear). `"quoted text"` is one phrase.
    pub text: String,
    #[serde(default)]
    pub scope: Scope,
    /// Messages at or after this time.
    #[serde(default)]
    pub from: Option<Ts>,
    /// Messages before this time.
    #[serde(default)]
    pub to: Option<Ts>,
    #[serde(default)]
    pub tool: Option<Tool>,
    #[serde(default)]
    pub pinned_only: bool,
    /// Results to return, newest first (0 means 50; at most 500). "더 보기" asks for more.
    #[serde(default)]
    pub limit: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Hit {
    pub message: Message,
    pub session_title: String,
    pub project_name: String,
    pub tool: Tool,
    /// One line around the first match ("…" where cut).
    pub snippet: String,
    /// Byte ranges of the matches inside `snippet`.
    pub highlights: Vec<(u32, u32)>,
    pub pinned: bool,
}

/// The cursor is meaningful only on the host and for the query that issued it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SearchCursor {
    /// Changes when a row id can be reused or a backup replaces the records.
    #[serde(default)]
    pub generation: Uuid,
    pub max_rid: i64,
    pub last_at: String,
    pub last_rid: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageQuery {
    pub search: SearchQuery,
    pub after: Option<SearchCursor>,
}

/// Just the preview needed by a result row. Read the whole message through records.context.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SearchRow {
    pub id: MessageId,
    pub project_id: ProjectId,
    pub session_id: SessionId,
    pub at: Ts,
    pub role: Role,
    pub sidechain: bool,
    pub session_title: String,
    pub project_name: String,
    pub tool: Tool,
    pub snippet: String,
    pub highlights: Vec<(u32, u32)>,
    pub pinned: bool,
    /// This host owns the session, so it is the preferred place to open it.
    pub original: bool,
}

impl From<Hit> for SearchRow {
    fn from(hit: Hit) -> Self {
        let m = hit.message;
        Self {
            id: m.id,
            session_id: m.session_id,
            project_id: m.project_id,
            at: m.at,
            role: m.role,
            sidechain: m.sidechain,
            session_title: hit.session_title,
            project_name: hit.project_name,
            tool: hit.tool,
            snippet: hit.snippet,
            highlights: hit.highlights,
            pinned: hit.pinned,
            original: false,
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct SearchPage {
    /// Start a fresh search before appending rows from a different database generation.
    #[serde(default)]
    pub stale: bool,
    pub hits: Vec<SearchRow>,
    pub next: Option<SearchCursor>,
    pub collecting: u32,
    pub incomplete: u32,
    pub scanned: bool,
    pub index_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct SearchResult {
    pub hits: Vec<Hit>,
    /// All matches in scope (hits holds at most `limit`).
    pub total: u64,
    /// Sessions in scope whose run is alive: their newest messages may not be searchable yet.
    pub collecting: u32,
    /// Sessions in scope whose collection failed or whose transcript is missing.
    pub incomplete: u32,
    /// The query was shorter than three characters and was matched by scanning.
    pub scanned: bool,
    /// The keyword index could not be used; results come from a slower scan.
    #[serde(default)]
    pub index_error: Option<String>,
}

/// Transcript order can tie across imported histories. The UUID breaks ties in the
/// same order on the execution host and a synced copy.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ConversationCursor {
    pub seq: i64,
    pub id: MessageId,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct ConversationQuery {
    pub session_id: SessionId,
    /// Exclusive upper bound. Omit to read the newest dialogue.
    #[serde(default)]
    pub before: Option<ConversationCursor>,
    /// Only what was written before this time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<Ts>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConversationMessage {
    pub seq: i64,
    pub id: MessageId,
    pub role: Role,
    pub text: String,
    /// More UTF-8 bytes are available through records.message_text_page.
    pub truncated: bool,
    /// When it was written. A host older than this field does not say.
    #[serde(default)]
    pub at: Option<Ts>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct ConversationPage {
    /// Main user and assistant messages, oldest first within the page.
    pub messages: Vec<ConversationMessage>,
    pub has_older: bool,
    /// When the first message after this page was written; none while the page ends the dialogue.
    #[serde(default)]
    pub next_at: Option<Ts>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct MessageTextQuery {
    pub session_id: SessionId,
    pub id: MessageId,
    /// UTF-8 byte offset. Start at zero or at the byte length of the preview.
    #[serde(default)]
    pub offset: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MessageTextPage {
    pub text: String,
    /// Continue at this absolute byte offset to read the rest of the same message.
    pub next_offset: Option<u64>,
}

/// What to read around.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Anchor {
    Message {
        id: MessageId,
    },
    /// The newest messages of a session ("이 세션 기록").
    SessionEnd {
        id: SessionId,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct ContextQuery {
    pub anchor: Anchor,
    /// Messages before the anchor to include.
    pub before: u32,
    /// Messages after the anchor to include.
    pub after: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Context {
    /// Stable id of the execution host when reading a synced copy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_host: Option<Uuid>,
    pub session_id: SessionId,
    pub session_title: String,
    pub tool: Tool,
    pub project_id: ProjectId,
    pub workspace_id: WorkspaceId,
    /// The anchor message (None for an empty session).
    pub anchor: Option<MessageId>,
    pub messages: Vec<Message>,
    pub has_before: bool,
    pub has_after: bool,
    /// Pins on the shown messages: (message, pin).
    pub pins: Vec<(MessageId, PinId)>,
    #[serde(default)]
    pub handoff_links: Vec<HandoffLink>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HandoffLink {
    pub session_id: SessionId,
    pub title: String,
    /// True for the earlier conversation, false for a session started from this one.
    pub source: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PinKind {
    /// A whole message.
    Message,
    /// A selected part of a message.
    Excerpt,
    /// Text selected in a terminal; not linked to a message ("터미널 발췌").
    Terminal,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Pin {
    pub id: PinId,
    pub kind: PinKind,
    pub title: String,
    pub note: String,
    /// Snapshot of the pinned text, kept even when the source is gone.
    pub text: String,
    pub message_id: Option<MessageId>,
    pub session_id: Option<SessionId>,
    pub project_id: Option<ProjectId>,
    /// Session title when pinned.
    pub session_title: String,
    pub tool: Option<Tool>,
    /// Time of the pinned message (or of the pin for terminal excerpts).
    pub source_at: Ts,
    pub created_at: Ts,
    pub updated_at: Ts,
    /// The pinned message is still in the records. Always false for terminal excerpts.
    pub source_available: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PinSource {
    Message {
        message_id: MessageId,
    },
    Excerpt {
        message_id: MessageId,
        text: String,
    },
    Terminal {
        session_id: SessionId,
        text: String,
    },
    /// The newest assistant answer of a session (the session bar's 핀 button).
    LatestAnswer {
        session_id: SessionId,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NewPin {
    pub source: PinSource,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct PinQuery {
    #[serde(default)]
    pub project_id: Option<ProjectId>,
    #[serde(default)]
    pub session_id: Option<SessionId>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PinUpdate {
    pub id: PinId,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
}

/// The end of the newest completed turn of a session.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TurnInfo {
    pub session_id: SessionId,
    /// Newest assistant answer collected so far.
    pub last_answer: Option<Message>,
    /// When the CLI reported the newest finished turn (Claude turn end, Codex task complete).
    pub turn_ended_at: Option<Ts>,
}

method!(RecordsStatus, "records.status", StatusQuery => Vec<CaptureStatus>, [topic::MESSAGES, topic::SESSIONS]);
method!(RecordsSearchPage, "records.search_page", PageQuery => SearchPage, [topic::MESSAGES, topic::PINS, topic::SESSIONS]);
method!(RecordsSearch, "records.search", SearchQuery => SearchResult, [topic::MESSAGES, topic::PINS, topic::SESSIONS]);
method!(RecordsConversationPage, "records.conversation_page", ConversationQuery => ConversationPage, [topic::MESSAGES]);
method!(RecordsMessageTextPage, "records.message_text_page", MessageTextQuery => MessageTextPage, [topic::MESSAGES]);
method!(RecordsContext, "records.context", ContextQuery => Context, [topic::MESSAGES, topic::PINS, topic::SESSIONS]);
method!(RecordsTurn, "records.turn", ById => TurnInfo, [topic::MESSAGES]);
// Read the transcript of a session now (also for ended sessions, e.g. after "기록 파일 없음").
method!(RecordsCollect, "records.collect", ById => CaptureStatus);
method!(PinsList, "pins.list", PinQuery => Vec<Pin>, [topic::PINS, topic::MESSAGES]);
method!(PinsGet, "pins.get", ById => Option<Pin>, [topic::PINS, topic::MESSAGES]);
method!(PinsCreate, "pins.create", NewPin => Pin);
method!(PinsUpdate, "pins.update", PinUpdate => Pin);
// Unpin: removes the pin only; the message stays in the records.
method!(PinsRemove, "pins.remove", ById => ());
