//! The assistant: a CLI session in a hidden system project that operates Runwick for the person.
//! Only Runwick windows start it, list its conversations and answer its cards.

use crate::Ts;
use crate::api::projects::{ById, ProjectId, WorkspaceId};
use crate::api::sessions::{SessionId, SessionInfo, Tool};
use crate::method;
use crate::rpc::topic;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AssistantState {
    /// This computer's assistant project and its workspace; `None` until the first
    /// `assistant.start` (reading never creates them).
    pub project_id: Option<ProjectId>,
    pub workspace_id: Option<WorkspaceId>,
    /// The sessions this computer started as the assistant and the assistant conversations synced
    /// from other computers (records only), newest first, without archived ones. A worker or any
    /// other session in the assistant's folder is not one of them.
    pub conversations: Vec<SessionInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StartAssistant {
    pub tool: Tool,
    /// An assistant conversation whose open delegated work the new one takes over. The old
    /// conversation keeps running.
    #[serde(default)]
    pub inherit_from: Option<SessionId>,
    /// Run it as a chat (`api::chat`) and not in a terminal.
    #[serde(default)]
    pub chat: bool,
    pub cols: u16,
    pub rows: u16,
}

/// What a window looks at right now; the host keeps the last one any window sent.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Focus {
    #[serde(default)]
    pub project_id: Option<ProjectId>,
    #[serde(default)]
    pub workspace_id: Option<WorkspaceId>,
    #[serde(default)]
    pub session_id: Option<SessionId>,
}

/// Event asking the windows (and only them) to show a place; its data is a [`ShowRequest`].
pub const EVENT_SHOW: &str = "assistant.show";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ShowRequest {
    pub project_id: ProjectId,
    #[serde(default)]
    pub workspace_id: Option<WorkspaceId>,
    #[serde(default)]
    pub session_id: Option<SessionId>,
}

/// What a card is about.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CardKind {
    ProjectAdd,
    ProjectUpdate,
    ProjectArchive,
    WorktreeNew,
    WorktreeRemove,
    SessionStart,
    SessionRename,
    SessionStop,
    SessionArchive,
    Delegate,
    Send,
    NoteAdd,
    NoteAppend,
    NoteDelete,
    /// Places the assistant found ([`Card::items`]); nothing was changed.
    Results,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CardStatus {
    /// Nothing was done yet: the person has to allow it.
    Waiting,
    /// Allowed, and being done.
    Running,
    Done,
    Failed,
    Denied,
    /// Nobody answered in time; it was not done.
    Expired,
    Undone,
}

/// Where a card leads, as far as it has such a place.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CardTarget {
    #[serde(default)]
    pub project_id: Option<ProjectId>,
    #[serde(default)]
    pub workspace_id: Option<WorkspaceId>,
    #[serde(default)]
    pub session_id: Option<SessionId>,
    #[serde(default)]
    pub note_id: Option<Uuid>,
}

/// One thing the assistant did, or asks to do, in its conversation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Card {
    pub id: Uuid,
    pub assistant_id: SessionId,
    pub kind: CardKind,
    pub status: CardStatus,
    /// One line.
    pub summary: String,
    /// The whole text the person is asked to allow (or that was sent), never shortened.
    pub detail: Option<String>,
    /// Why it failed, for [`CardStatus::Failed`].
    pub error: Option<String>,
    pub target: CardTarget,
    pub created_at: Ts,
    /// When the person answered; `None` when nobody was asked or nobody answered.
    pub decided_at: Option<Ts>,
    /// `assistant.undo` would accept it now.
    pub can_undo: bool,
    /// The places of a [`CardKind::Results`] card.
    pub items: Vec<CardItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CardItem {
    pub label: String,
    pub target: CardTarget,
}

/// The person's answer to a waiting card.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct Decide {
    pub card_id: Uuid,
    pub allow: bool,
}

method!(AssistantGet, "assistant.get", () => AssistantState, [topic::PROJECTS, topic::SESSIONS]);
method!(AssistantStart, "assistant.start", StartAssistant => SessionInfo);
method!(AssistantFocus, "assistant.focus", Focus => ());
// The newest cards of the conversation with this session id, newest first.
method!(AssistantCards, "assistant.cards", ById => Vec<Card>, [topic::ASSISTANT]);
method!(AssistantDecide, "assistant.decide", Decide => Card);
method!(AssistantUndo, "assistant.undo", ById => Card);
