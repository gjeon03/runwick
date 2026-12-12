//! `ctl.*`: what the assistant session may do to Runwick itself (`runwick ctl …`). The host
//! accepts these only from the assistant's own running CLI, never from a window or another
//! session. Places are named by references: `p:<project>`, `w:<project>/<workspace>`, `s:<id>`,
//! `n:<id>`.

use crate::api::projects::{Project, Workspace};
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
}

/// A change to one project. Archiving comes alone and waits for the person.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProjectEdit {
    pub target: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub favorite: Option<bool>,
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
method!(CtlWorkspaces, "ctl.workspaces", Target => Vec<WorkspaceRow>);
method!(CtlWorktreeNew, "ctl.worktree_new", WorktreeNew => WorkspaceRow);
method!(CtlWorktreeRemove, "ctl.worktree_remove", Target => ());
