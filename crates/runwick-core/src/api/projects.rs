//! Projects (a folder or repository) and their workspaces (the actual working folder that
//! sessions and documents belong to). Opening a folder creates the default workspace.

use crate::Ts;
use crate::method;
use crate::rpc::topic;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub type ProjectId = Uuid;
pub type WorkspaceId = Uuid;
pub type ProjectGroupId = Uuid;

/// What a project is for. The assistant project is a hidden system project, not shown in lists.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProjectKind {
    #[default]
    Normal,
    Assistant,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Project {
    pub id: ProjectId,
    pub name: String,
    /// Absolute folder on the host that owns this record.
    pub root: String,
    pub is_git: bool,
    pub favorite: bool,
    pub archived: bool,
    pub created_at: Ts,
    pub last_opened_at: Option<Ts>,
    /// Whether `root` exists right now (records stay readable when it does not).
    #[serde(default)]
    pub root_exists: bool,
    /// `origin` remote URL when known; used to match projects across computers.
    #[serde(default)]
    pub remote_url: Option<String>,
    #[serde(default)]
    pub order_index: i64,
    #[serde(default)]
    pub group_id: Option<ProjectGroupId>,
    /// View-only links to another device do not participate in local organization.
    #[serde(default)]
    pub remote_only: bool,
    #[serde(default)]
    pub kind: ProjectKind,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProjectGroup {
    pub id: ProjectGroupId,
    pub name: String,
    pub order_index: i64,
    pub collapsed: bool,
}

/// Move one project before an anchor in the destination group; None appends it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectMove {
    pub id: ProjectId,
    pub group_id: Option<ProjectGroupId>,
    pub before: Option<ProjectId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectGroupCreate {
    pub name: String,
    /// Optional project to move into the new group in the same transaction.
    pub project: Option<ProjectId>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProjectGroupUpdate {
    pub id: ProjectGroupId,
    pub name: Option<String>,
    pub collapsed: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectGroupMove {
    pub id: ProjectGroupId,
    pub before: Option<ProjectGroupId>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceKind {
    /// Created automatically for the project folder.
    Default,
    /// A separate git worktree made by "분리해서 작업".
    Worktree,
}

/// A workspace whose folder and runs live on another registered device.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RemoteLink {
    pub device_id: Uuid,
    /// Workspace id inside the remote host's own records.
    pub remote_workspace_id: WorkspaceId,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Workspace {
    pub id: WorkspaceId,
    pub project_id: ProjectId,
    pub name: String,
    pub path: String,
    pub kind: WorkspaceKind,
    /// Current branch read from git (None for non-git folders or detached HEAD).
    #[serde(default)]
    pub branch: Option<String>,
    /// Branch or revision the worktree started from.
    #[serde(default)]
    pub base_ref: Option<String>,
    pub archived: bool,
    pub created_at: Ts,
    pub last_used_at: Option<Ts>,
    #[serde(default)]
    pub path_exists: bool,
    #[serde(default)]
    pub remote: Option<RemoteLink>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct OpenFolder {
    pub path: String,
}

/// A new folder `name` in `parent`, opened as a project; with `git`, a repository with one empty
/// commit.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CreateFolder {
    pub parent: String,
    pub name: String,
    #[serde(default)]
    pub git: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Created {
    pub opened: Opened,
    /// What of the git setup did not happen, and why (the folder and project are there).
    #[serde(default)]
    pub note: Option<String>,
}

/// Why `name` (surrounding spaces aside) cannot be a new folder's name, if it cannot.
pub fn folder_name_problem(name: &str) -> Option<&'static str> {
    let name = name.trim();
    if name.is_empty() {
        Some("이름을 적어 주세요")
    } else if name.contains(['/', '\0']) {
        Some("이름에 /는 쓸 수 없어요")
    } else if name == "." || name == ".." {
        Some("쓸 수 없는 이름이에요")
    } else if name.len() > 255 {
        Some("이름이 너무 길어요")
    } else {
        None
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Opened {
    pub project: Project,
    pub workspace: Workspace,
    /// False when the folder was already known (re-opening moves to the existing project).
    pub created: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProjectUpdate {
    pub id: ProjectId,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub favorite: Option<bool>,
    #[serde(default)]
    pub archived: Option<bool>,
    /// Re-link the project to a folder (for example after moving it or on another computer).
    #[serde(default)]
    pub root: Option<String>,
    #[serde(default)]
    pub touch: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct WorkspaceQuery {
    #[serde(default)]
    pub project_id: Option<ProjectId>,
    #[serde(default)]
    pub include_archived: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct WorkspaceUpdate {
    pub id: WorkspaceId,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub archived: Option<bool>,
    #[serde(default)]
    pub touch: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ById {
    pub id: Uuid,
}

method!(ProjectsList, "projects.list", () => Vec<Project>, [topic::PROJECTS]);
method!(ProjectsOpen, "projects.open", OpenFolder => Opened);
method!(ProjectsCreate, "projects.create", CreateFolder => Created);
method!(ProjectsUpdate, "projects.update", ProjectUpdate => Project);
method!(ProjectsMove, "projects.move", ProjectMove => ());
method!(ProjectGroupsList, "project_groups.list", () => Vec<ProjectGroup>, [topic::PROJECTS]);
method!(ProjectGroupsCreate, "project_groups.create", ProjectGroupCreate => ProjectGroup);
method!(ProjectGroupsUpdate, "project_groups.update", ProjectGroupUpdate => ProjectGroup);
method!(ProjectGroupsDelete, "project_groups.delete", ById => ());
method!(ProjectGroupsMove, "project_groups.move", ProjectGroupMove => ());
method!(WorkspacesList, "workspaces.list", WorkspaceQuery => Vec<Workspace>, [topic::WORKSPACES, topic::PROJECTS]);
method!(WorkspacesUpdate, "workspaces.update", WorkspaceUpdate => Workspace);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_trimmed_and_unicode_is_fine() {
        for ok in ["new-api", "  새 프로젝트  ", ".hidden", "a b", &"x".repeat(255)] {
            assert_eq!(folder_name_problem(ok), None, "{ok}");
        }
    }

    #[test]
    fn bad_names_say_why() {
        assert_eq!(folder_name_problem(""), Some("이름을 적어 주세요"));
        assert_eq!(folder_name_problem("   "), Some("이름을 적어 주세요"));
        assert_eq!(folder_name_problem("a/b"), Some("이름에 /는 쓸 수 없어요"));
        assert_eq!(folder_name_problem("a\0b"), Some("이름에 /는 쓸 수 없어요"));
        assert_eq!(folder_name_problem("."), Some("쓸 수 없는 이름이에요"));
        assert_eq!(folder_name_problem(".."), Some("쓸 수 없는 이름이에요"));
        // 86 × 3 bytes = 258 bytes.
        assert_eq!(folder_name_problem(&"가".repeat(86)), Some("이름이 너무 길어요"));
    }
}
