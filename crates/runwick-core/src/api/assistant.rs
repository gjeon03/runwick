//! The assistant: a CLI session in a hidden system project that operates Runwick for the person.
//! Only Runwick windows start it or list its conversations.

use crate::api::projects::{ProjectId, WorkspaceId};
use crate::api::sessions::{SessionId, SessionInfo, Tool};
use crate::method;
use crate::rpc::topic;
use serde::{Deserialize, Serialize};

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

method!(AssistantGet, "assistant.get", () => AssistantState, [topic::PROJECTS, topic::SESSIONS]);
method!(AssistantStart, "assistant.start", StartAssistant => SessionInfo);
method!(AssistantFocus, "assistant.focus", Focus => ());
