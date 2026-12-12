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
    /// Assistant conversations of every assistant project (including one synced from another
    /// computer), newest first, without workers, shells and archived sessions.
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

method!(AssistantGet, "assistant.get", () => AssistantState, [topic::PROJECTS, topic::SESSIONS]);
method!(AssistantStart, "assistant.start", StartAssistant => SessionInfo);
