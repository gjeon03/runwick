//! `ctl.*`: what the assistant session may do to Runwick itself (`runwick ctl …`). The host
//! accepts these only from the assistant's own running CLI, never from a window or another
//! session. Places are named by references: `p:<project>`, `w:<project>/<workspace>`, `s:<id>`,
//! `n:<id>`.

use crate::Ts;
use crate::api::collab::ReqStatus;
use crate::api::projects::{Project, ProjectGroupId, Workspace};
use crate::api::records::Role;
use crate::api::sessions::Tool;
use crate::method;
use serde::{Deserialize, Serialize};

/// One place, named by a reference. `p:` may be left out.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Target {
    pub target: String,
}

/// A place as the commands print it: `reference (label)`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Place {
    /// What other commands accept for this place: its name or short id, or its folder or full id
    /// where the short form fits several.
    pub reference: String,
    /// What tells it apart for a person: the folder of a project or workspace, the title of a
    /// session.
    pub label: String,
}

/// Where the person's window looks, or looked last when none is open. A place that is gone,
/// archived or not the assistant's to see is left out.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Where {
    pub window_open: bool,
    pub project: Option<Place>,
    pub workspace: Option<Place>,
    pub session: Option<Place>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Shown {
    pub place: Place,
    /// False when no window was there to show it.
    pub window_open: bool,
}

method!(CtlWhere, "ctl.where", () => Where);
method!(CtlShow, "ctl.show", Target => Shown);

/// A project as the commands print it: the reference that leads back to it, and the record with
/// every text that came from the person's data passed through the card filter.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProjectRow {
    pub place: Place,
    pub project: Project,
    /// Name of the group it is in.
    #[serde(default)]
    pub group: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GroupRow {
    pub id: ProjectGroupId,
    pub name: String,
    /// How many projects the assistant can see in it.
    pub projects: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GroupNew {
    pub name: String,
}

/// [`ProjectRow`] for a workspace.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WorkspaceRow {
    pub place: Place,
    pub workspace: Workspace,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProjectAdd {
    /// An absolute folder, or one starting with `~/`.
    pub path: String,
    /// The name of a project this creates; a project that exists keeps its name.
    #[serde(default)]
    pub name: Option<String>,
    /// A group to put it in, by name or id; also a project that exists.
    #[serde(default)]
    pub group: Option<String>,
}

/// A change to one project. Archiving comes alone and waits for the person.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProjectEdit {
    pub target: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub favorite: Option<bool>,
    /// The group to move it to, by name or id; empty takes it out of its group.
    #[serde(default)]
    pub group: Option<String>,
    /// Only `true`: a project comes back by adding its folder again.
    #[serde(default)]
    pub archived: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WorktreeNew {
    /// The project whose default workspace the worktree is split from.
    pub project: String,
    pub branch: String,
}

method!(CtlProjects, "ctl.projects", () => Vec<ProjectRow>);
method!(CtlProjectAdd, "ctl.project_add", ProjectAdd => ProjectRow);
method!(CtlProjectUpdate, "ctl.project_update", ProjectEdit => ProjectRow);
// Groups are named by their name or id. A new title in `Rename` is the new name.
method!(CtlGroups, "ctl.groups", () => Vec<GroupRow>);
method!(CtlGroupNew, "ctl.group_new", GroupNew => GroupRow);
method!(CtlGroupRename, "ctl.group_rename", Rename => GroupRow);
method!(CtlGroupDelete, "ctl.group_delete", Target => ());
method!(CtlWorkspaces, "ctl.workspaces", Target => Vec<WorkspaceRow>);
method!(CtlWorktreeNew, "ctl.worktree_new", WorktreeNew => WorkspaceRow);
method!(CtlWorktreeRemove, "ctl.worktree_remove", Target => ());

/// Which sessions `ctl.sessions` lists; every one in reach without it.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SessionFilter {
    /// Every state but [`SessionState::Stopped`].
    Running,
    /// Only [`SessionState::Waiting`].
    Waiting,
}

/// What a session does right now, in one word: never what its program printed.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    /// The CLI comes up.
    Starting,
    /// It answers (a shell: it prints, or runs a program).
    Working,
    /// It asks the person: an approval, a choice, a sign-in.
    Waiting,
    /// It runs and has nothing to do.
    Idle,
    /// No run.
    Stopped,
}

/// A session as the commands print it. Nothing in it is text a program printed on a screen:
/// such text could pose as an instruction to the assistant.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionRow {
    pub place: Place,
    pub workspace: Place,
    pub tool: Tool,
    pub state: SessionState,
    /// The assistant that asks started it, or gave it its work.
    pub mine: bool,
    pub last_active: Option<Ts>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SessionsIn {
    /// Only the sessions of this project.
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub filter: Option<SessionFilter>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StartIn {
    /// A workspace, or a project for its default workspace.
    pub place: String,
    pub tool: Tool,
    #[serde(default)]
    pub title: Option<String>,
    /// The first message to an agent CLI. A shell takes none.
    #[serde(default)]
    pub prompt: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Rename {
    pub target: String,
    pub title: String,
}

/// Work for a new session that reports back to the assistant.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DelegateIn {
    /// A workspace, or a project for its default workspace.
    pub place: String,
    pub tool: Tool,
    /// Work in a new worktree on this new branch.
    #[serde(default)]
    pub split: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    pub task: String,
    /// The same key again returns the work it was first used for.
    #[serde(default)]
    pub key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DelegatedRow {
    /// What `runwick wait` and `runwick result` take.
    pub receipt: String,
    /// The key was used before: this is that work, and nothing new was started.
    pub reused: bool,
    pub status: ReqStatus,
    /// The session that does the work.
    pub session: SessionRow,
}

method!(CtlSessions, "ctl.sessions", SessionsIn => Vec<SessionRow>);
method!(CtlSessionStart, "ctl.session_start", StartIn => SessionRow);
method!(CtlSessionRename, "ctl.session_rename", Rename => SessionRow);
method!(CtlSessionStop, "ctl.session_stop", Target => ());
method!(CtlSessionArchive, "ctl.session_archive", Target => ());
method!(CtlDelegate, "ctl.delegate", DelegateIn => DelegatedRow);

/// A message for a session that runs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SendText {
    pub target: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Sent {
    pub session: SessionRow,
    /// The work this became, for a worker of the assistant: queued while it is busy. What was
    /// typed into any other session has none.
    pub receipt: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WaitTurn {
    pub target: String,
    /// 1 to 3,600.
    pub timeout_secs: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Waited {
    pub session: SessionRow,
    /// The time was up first: the session may still be at it.
    pub timed_out: bool,
}

method!(CtlSend, "ctl.send", SendText => Sent);
method!(CtlWait, "ctl.wait", WaitTurn => Waited);

/// The last lines of a session's conversation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ReadLast {
    pub target: String,
    /// 1 to 200; 0 means 20.
    #[serde(default)]
    pub last: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ReadLines {
    pub place: Place,
    /// Oldest first.
    pub lines: Vec<Line>,
    /// Older lines exist.
    pub more: bool,
}

/// What the person or the agent wrote: never a tool's output, nor what a CLI's own subagent wrote.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Line {
    /// [`Role::User`] or [`Role::Assistant`].
    pub role: Role,
    pub text: String,
    pub at: Ts,
    /// The text was longer and is cut here.
    pub cut: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SearchText {
    /// Words that all appear; `"quoted text"` is one.
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Found {
    /// The newest, at most 20.
    pub hits: Vec<FoundRow>,
    /// All that match.
    pub total: u64,
    /// Sessions whose record could not be read whole: they may hold more.
    pub incomplete: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FoundRow {
    pub session: Place,
    /// The name of its project.
    pub project: String,
    pub tool: Tool,
    pub role: Role,
    pub at: Ts,
    pub snippet: String,
    /// The other commands reach the session. Archived ones, closed tabs and conversations of
    /// other computers can only be read.
    pub in_reach: bool,
}

method!(CtlRead, "ctl.read", ReadLast => ReadLines);
method!(CtlSearch, "ctl.search", SearchText => Found);

/// Which notes `ctl.notes` lists: the notes of one project, or without it the shared note and the
/// notes of every project in reach.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NotesIn {
    #[serde(default)]
    pub project: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NoteAdd {
    /// A project is required: the shared note is one note, and is only appended to.
    pub project: String,
    pub title: String,
    pub body: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NoteAppend {
    /// `n:<id>`.
    pub target: String,
    pub text: String,
}

/// A note as the commands print it. Title and body passed the card filter.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NoteRow {
    /// `n:<id>`.
    pub reference: String,
    /// `None` for the shared note.
    pub project: Option<Place>,
    pub title: String,
    pub body: String,
    /// The body is longer than shown here.
    pub cut: bool,
    pub updated_at: Ts,
}

method!(CtlNotes, "ctl.notes", NotesIn => Vec<NoteRow>);
method!(CtlNoteAdd, "ctl.note_add", NoteAdd => NoteRow);
method!(CtlNoteAppend, "ctl.note_append", NoteAppend => NoteRow);
method!(CtlNoteDelete, "ctl.note_delete", Target => ());
