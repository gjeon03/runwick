//! Continue a conversation that was started in an ordinary terminal (`docs/session-import.md`).
//! The same conversation is reopened by its own CLI; its file is never copied or changed, and it
//! never runs in two places at once.

use crate::Ts;
use crate::api::projects::{ById, WorkspaceId};
use crate::api::sessions::{SessionId, Tool};
use crate::method;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Topic for waiting imports and the setting.
pub const TOPIC: &str = "import";

/// Whether a CLI outside Runwick has the conversation open now.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Running {
    No,
    Yes,
    /// It could not be found out: only the person can say that it ended.
    Unknown,
}

/// A conversation of a CLI on this computer.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Found {
    pub tool: Tool,
    /// The CLI's own id of the conversation.
    pub conversation: String,
    pub title: String,
    /// The folder it was started in, and continues in.
    pub cwd: String,
    pub last_active_at: Ts,
    pub running: Running,
    /// The Runwick session that already holds it.
    #[serde(default)]
    pub session: Option<SessionId>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InWorkspace {
    pub workspace_id: WorkspaceId,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ImportStart {
    pub workspace_id: WorkspaceId,
    pub tool: Tool,
    pub conversation: String,
    pub chat: bool,
}

/// How far an import got.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Step {
    /// A CLI in a terminal asked; the person has not answered.
    Asking,
    /// It opens as soon as the terminal's CLI ends.
    Waiting,
    /// The person has to say that the terminal's CLI ended.
    Unsure,
    /// Its CLI is starting.
    Opening,
    Opened {
        session: SessionId,
    },
    Failed {
        reason: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Import {
    pub id: Uuid,
    pub tool: Tool,
    pub conversation: String,
    pub title: String,
    pub cwd: String,
    /// `None`: the folder is in no project yet; accepting adds `folder` as one.
    #[serde(default)]
    pub workspace_id: Option<WorkspaceId>,
    /// The folder accepting adds as a project when `workspace_id` is `None`.
    pub folder: String,
    pub step: Step,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Accept {
    pub id: Uuid,
    pub chat: bool,
    /// The person says that the terminal's CLI ended ([`Step::Unsure`]).
    #[serde(default)]
    pub ended: bool,
}

/// What the CLI in the terminal hears back.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Asked {
    pub tool: Tool,
    pub title: String,
    pub folder: String,
}

/// The skill that lets Claude Code and Codex in a terminal ask for an import.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SkillState {
    pub on: bool,
    /// The files turning it on writes, and turning it off removes.
    pub files: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SetSkill {
    pub on: bool,
}

method!(ImportFind, "import.find", InWorkspace => Vec<Found>);
method!(ImportOpen, "import.open", ImportStart => Import, [TOPIC]);
method!(ImportPending, "import.pending", () => Vec<Import>, [TOPIC]);
method!(ImportAccept, "import.accept", Accept => Import, [TOPIC]);
// Decline, stop waiting, or take note of a finished one. True for the first caller only, so one
// window shows the opened session.
method!(ImportDismiss, "import.dismiss", ById => bool, [TOPIC]);
method!(ImportSkill, "import.skill", () => SkillState, [TOPIC]);
method!(ImportSetSkill, "import.set_skill", SetSkill => SkillState, [TOPIC]);
// The only one a program outside Runwick may call. It names nothing: the host finds the
// conversation from the calling process, and all it can do is ask the person.
method!(ImportAsk, "import.ask", () => Asked, [TOPIC]);
