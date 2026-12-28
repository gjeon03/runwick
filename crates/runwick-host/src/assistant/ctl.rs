//! The `ctl` methods: what the assistant does to Runwick. Register each through [`gate::add`].
//! Those about sessions are in `sessions`, what is said to them in `messages`, and reading their
//! records in `records`. The person's notes are in `notes`.

mod groups;
mod messages;
mod notes;
mod records;
mod sessions;

use super::cards::{self, Done, one_line};
use super::{gate, refs};
use crate::git::git;
use crate::host::{Ctx, Host};
use crate::projects::{get_project, get_workspace, open_folder, update_project};
use crate::router::Router;
use crate::store::{Store, db_err};
use crate::worktree;
use runwick_core::api::assistant::{CardKind, CardTarget, EVENT_SHOW, ShowRequest};
use runwick_core::api::ctl::*;
use runwick_core::api::projects::{Project, ProjectUpdate, Workspace, WorkspaceKind};
use runwick_core::api::sessions::SessionId;
use runwick_core::api::worktree::{Create, Remove, RemoveCheck, StepKind, StepState};
use runwick_core::paths;
use runwick_core::rpc::{RpcError, codes, to_value, topic};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub fn register(r: &mut Router) {
    gate::add::<CtlWhere, _, _>(r, |ctx: Ctx, _me, _: ()| async move { current(&ctx.host) });
    gate::add::<CtlShow, _, _>(r, |ctx: Ctx, _me, p: Target| async move { show(&ctx.host, &p.target) });
    gate::add::<CtlProjects, _, _>(r, |ctx: Ctx, _me, _: ()| async move { projects(&ctx.host.store) });
    gate::add::<CtlProjectAdd, _, _>(r, |ctx: Ctx, me, p: ProjectAdd| async move { project_add(&ctx.host, me, p) });
    gate::add::<CtlProjectUpdate, _, _>(r, |ctx: Ctx, me, p: ProjectEdit| async move {
        project_update(&ctx.host, me, p).await
    });
    gate::add::<CtlWorkspaces, _, _>(
        r,
        |ctx: Ctx, _me, p: Target| async move { workspaces(&ctx.host.store, &p.target) },
    );
    gate::add::<CtlWorktreeNew, _, _>(
        r,
        |ctx: Ctx, me, p: WorktreeNew| async move { worktree_new(&ctx.host, me, p).await },
    );
    gate::add::<CtlWorktreeRemove, _, _>(r, |ctx: Ctx, me, p: Target| async move {
        worktree_remove(&ctx.host, me, &p.target).await
    });
    groups::register(r);
    sessions::register(r);
    messages::register(r);
    records::register(r);
    notes::register(r);
}

/// Whether the assistant `me` started the session for the person, or gave it its work.
fn is_mine(store: &Store, me: SessionId, id: SessionId) -> Result<bool, RpcError> {
    store
        .with(|c| {
            c.query_row(
                "SELECT EXISTS (SELECT 1 FROM assistant_owned WHERE session_id = ?1 AND assistant_id = ?2)
                     OR EXISTS (SELECT 1 FROM sessions WHERE id = ?1 AND parent_id = ?2)",
                [id, me],
                |r| r.get(0),
            )
        })
        .map_err(db_err)
}

/// Refuse text that a CLI would not read as words. At the start of their input line Claude Code and
/// Codex read `!`, `/` and `#` as commands of their own, and `!` runs a shell command without the
/// CLI's question for permission. Give it the text as it will be sent: filtered and trimmed.
fn begins_with_words(text: &str) -> Result<(), RpcError> {
    if text.trim_start().starts_with(['!', '/', '#', '！', '／', '＃']) {
        return Err(RpcError::invalid(
            "!, /, # 로 시작하는 글은 CLI가 자기 명령으로 읽어요. 낱말로 시작해 주세요 / a CLI reads text that starts with !, / or # as its own command; begin with a word",
        ));
    }
    Ok(())
}

/// Where the person looks. The focus is only what a window last said, so every part is checked
/// against the records again.
fn current(host: &Host) -> Result<Where, RpcError> {
    let store = &host.store;
    let focus = host.assistant.focus();
    let project = focus.project_id.map(|id| refs::project_in_reach(store, id)).transpose()?.flatten();
    let workspace = focus.workspace_id.map(|id| refs::workspace_in_reach(store, id)).transpose()?.flatten();
    let session = focus.session_id.map(|id| refs::session_in_reach(store, id)).transpose()?.flatten();
    Ok(Where {
        window_open: !host.bus.windows().is_empty(),
        project: project.map(|p| refs::project_place(store, &p)),
        workspace: workspace.map(|(p, w)| refs::workspace_place(store, &p, &w)),
        session: session.map(|s| refs::session_place(store, &s)),
    })
}

/// Ask the windows to open a place.
fn show(host: &Host, target: &str) -> Result<Shown, RpcError> {
    let store = &host.store;
    let target = target.trim();
    let (place, request) = if target.starts_with("w:") {
        let (p, w) = refs::find_workspace(store, target)?;
        let request = ShowRequest { project_id: p.id, workspace_id: Some(w.id), session_id: None };
        (refs::workspace_place(store, &p, &w), request)
    } else if target.starts_with("s:") {
        let s = refs::find_session(store, target)?;
        let request =
            ShowRequest { project_id: s.project_id, workspace_id: Some(s.workspace_id), session_id: Some(s.id) };
        (refs::session_place(store, &s), request)
    } else if target.starts_with("n:") {
        return Err(RpcError::invalid(
            "p:, w:, s: 참조만 창에서 열 수 있어요 / only p:, w: and s: references can be shown",
        ));
    } else {
        let p = refs::find_project(store, target)?;
        (refs::project_place(store, &p), ShowRequest { project_id: p.id, workspace_id: None, session_id: None })
    };
    let window_open = host.bus.event_to_windows(EVENT_SHOW, to_value(&request));
    Ok(Shown { place, window_open })
}

/// Longest name the assistant may give a project.
const MAX_NAME: usize = 200;

const HOME_UNKNOWN: &str = "Runwick의 폴더를 확인하지 못해 등록하지 않았어요 / cannot tell where Runwick's own folder is, so nothing was registered";

const HOME_FOLDER: &str = "Runwick의 폴더(비서 폴더 포함)는 프로젝트로 등록할 수 없어요 / Runwick's own folder, the assistant folder included, cannot be a project";

/// A project as the commands print it. Every text of the person's data passes the card filter.
fn project_row(store: &Store, p: &Project) -> ProjectRow {
    let project = Project {
        name: one_line(&p.name),
        root: one_line(&p.root),
        remote_url: p.remote_url.as_deref().map(one_line),
        ..p.clone()
    };
    ProjectRow { place: refs::project_place(store, p), group: groups::name_of(store, p), project }
}

fn workspace_row(store: &Store, p: &Project, w: &Workspace) -> WorkspaceRow {
    let workspace = Workspace {
        name: one_line(&w.name),
        path: one_line(&w.path),
        branch: w.branch.as_deref().map(one_line),
        base_ref: w.base_ref.as_deref().map(one_line),
        ..w.clone()
    };
    WorkspaceRow { place: refs::workspace_place(store, p, w), workspace }
}

fn projects(store: &Store) -> Result<Vec<ProjectRow>, RpcError> {
    Ok(refs::projects_in_reach(store)?.iter().map(|p| project_row(store, p)).collect())
}

fn workspaces(store: &Store, target: &str) -> Result<Vec<WorkspaceRow>, RpcError> {
    let p = refs::find_project(store, target)?;
    let all = refs::workspaces_in_reach(store, p.id)?;
    Ok(all.iter().map(|w| workspace_row(store, &p, w)).collect())
}

/// A name as the person will see it: filtered, and neither empty nor long.
fn given_name(name: &str) -> Result<String, RpcError> {
    let name = one_line(name.trim()).trim().to_string();
    if name.is_empty() {
        return Err(RpcError::invalid("이름을 비워 둘 수 없어요 / the name cannot be empty"));
    }
    if name.chars().count() > MAX_NAME {
        return Err(RpcError::invalid(format!(
            "이름은 {MAX_NAME}자까지예요 / names are at most {MAX_NAME} characters"
        )));
    }
    Ok(name)
}

/// The folder as given (absolute or `~/…`), with its links resolved. Never through the card
/// filter, and not trimmed: that may change unusual characters of a file name.
fn resolve_folder(path: &str) -> Result<PathBuf, RpcError> {
    let shown = one_line(path);
    let given = match path.strip_prefix("~/") {
        Some(rest) => paths::user_home().join(rest),
        None => PathBuf::from(path),
    };
    if !given.is_absolute() {
        return Err(RpcError::invalid(format!(
            "폴더는 / 나 ~/ 로 시작하는 전체 경로로 적어 주세요 / give the whole path, starting with / or ~/: {shown}"
        )));
    }
    let dir = given
        .canonicalize()
        .map_err(|_| RpcError::invalid(format!("폴더를 찾을 수 없어요 / no such folder: {shown}")))?;
    if !dir.is_dir() {
        return Err(RpcError::invalid(format!("폴더가 아니에요 / not a folder: {shown}")));
    }
    // A linked worktree is attached to the project of its main repository.
    let main = crate::git::find_repo_root(&dir).and_then(|top| crate::git::main_worktree_root(&top));
    if is_in_home(&dir)? || main.is_some_and(|main| is_in_home(&main).unwrap_or(true)) {
        return Err(RpcError::invalid(HOME_FOLDER));
    }
    Ok(dir)
}

/// Whether `dir` is RUNWICK_HOME or inside it. Compared by file identity (device and inode) of
/// the folder and each folder above it: another spelling of the same folder, such as
/// `/System/Volumes/Data/…`, is the same one. A home that exists but cannot be read is refused.
fn is_in_home(dir: &Path) -> Result<bool, RpcError> {
    use std::os::unix::fs::MetadataExt;
    let home = paths::home();
    let id = match std::fs::metadata(&home) {
        Ok(m) => (m.dev(), m.ino()),
        // No folder yet: only its own path can be it.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(dir.starts_with(&home)),
        Err(_) => return Err(RpcError::invalid(HOME_UNKNOWN)),
    };
    let named = home.canonicalize().unwrap_or(home);
    let same = |p: &Path| std::fs::metadata(p).is_ok_and(|m| (m.dev(), m.ino()) == id);
    Ok(dir.starts_with(&named) || dir.ancestors().any(same))
}

/// A local workspace at `path`, with its project: what [`open_folder`] reuses first.
fn workspace_at(store: &Store, path: &str) -> Result<Option<(Project, Workspace)>, RpcError> {
    let found: Option<(uuid::Uuid, uuid::Uuid)> = store
        .with(|c| {
            use rusqlite::OptionalExtension;
            c.query_row(
                "SELECT project_id, id FROM workspaces WHERE path = ?1 AND remote_device_id IS NULL
                 ORDER BY archived LIMIT 1",
                [path],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
        })
        .map_err(db_err)?;
    found.map(|(p, w)| Ok((get_project(store, p)?, get_workspace(store, w)?))).transpose()
}

fn folder_target(p: &Project, w: &Workspace) -> CardTarget {
    CardTarget { project_id: Some(p.id), workspace_id: Some(w.id), ..Default::default() }
}

/// Register a folder. A card is made only for what changed, and only a project this created can
/// be undone: undoing a card for a known project would archive the person's own.
fn project_add(host: &Host, me: SessionId, p: ProjectAdd) -> Result<ProjectRow, RpcError> {
    let store = &host.store;
    let dir = resolve_folder(&p.path)?;
    let name = p.name.as_deref().map(given_name).transpose()?;
    // Before anything is registered: a wrong name changes nothing.
    let group = p.group.as_deref().map(|g| groups::find(store, g)).transpose()?;
    let dir_s = dir.to_string_lossy().into_owned();
    let before = workspace_at(store, &dir_s)?;
    let opened = open_folder(store, &dir_s)?;
    host.bus.changed(&[topic::PROJECTS, topic::WORKSPACES]);
    let mut project = opened.project;
    let mut shown = format!("폴더: {}", one_line(&dir_s));
    let mut moved = false;
    if let Some(group) = &group {
        moved = groups::place(host, &project, Some(group))?;
        shown.push_str(&format!("\n그룹: {}", one_line(&group.name)));
        project = get_project(store, project.id)?;
    }
    if opened.created {
        if let Some(name) = name {
            project = update_project(store, &ProjectUpdate { id: project.id, name: Some(name), ..Default::default() })?;
            host.bus.changed(&[topic::PROJECTS]);
        }
        let summary = format!("프로젝트 등록 · {}", project.name);
        cards::record(
            host,
            me,
            CardKind::ProjectAdd,
            summary,
            Some(shown),
            folder_target(&project, &opened.workspace),
        )?;
    } else {
        let (summary, what) = match &before {
            Some((p, w)) if p.archived || w.archived => ("프로젝트 다시 쓰기", "보관했던 프로젝트를 다시 열었어요"),
            Some(_) if moved => ("그룹으로 옮기기", "이미 등록된 프로젝트를 그룹으로 옮겼어요"),
            Some(_) => ("", ""),
            None if opened.workspace.kind == WorkspaceKind::Worktree => {
                ("작업 공간 연결", "이 폴더를 프로젝트의 작업 공간으로 연결했어요")
            }
            None => ("프로젝트 폴더 연결", "다른 컴퓨터에서 온 프로젝트를 이 폴더에 연결했어요"),
        };
        if !summary.is_empty() {
            let target = folder_target(&project, &opened.workspace);
            cards::record(
                host,
                me,
                CardKind::ProjectUpdate,
                format!("{summary} · {}", project.name),
                Some(format!("{what}\n{shown}")),
                target,
            )?;
        }
    }
    Ok(project_row(store, &project))
}

/// How many sessions run in a project right now.
fn running_in_project(host: &Host, project: &Project) -> usize {
    host.sessions
        .running_ids()
        .into_iter()
        .filter_map(|id| crate::sessions::session_record(&host.store, id).ok())
        .filter(|s| s.project_id == project.id)
        .count()
}

async fn project_update(host: &Arc<Host>, me: SessionId, p: ProjectEdit) -> Result<ProjectRow, RpcError> {
    let store = &host.store;
    let project = refs::find_project(store, &p.target)?;
    match p.archived {
        Some(false) => {
            return Err(RpcError::invalid(
                "보관한 프로젝트는 폴더를 다시 등록해서 되살려요 (project_add) / bring a project back by adding its folder again",
            ));
        }
        Some(true) if p.name.is_some() || p.favorite.is_some() || p.group.is_some() => {
            return Err(RpcError::invalid(
                "보관은 다른 변경과 함께 할 수 없어요 / archiving comes alone, without a name, favorite or group",
            ));
        }
        None if p.name.is_none() && p.favorite.is_none() && p.group.is_none() => {
            return Err(RpcError::invalid("바꿀 것이 없어요 / nothing to change"));
        }
        _ => {}
    }
    if p.archived == Some(true) {
        let detail = format!(
            "폴더: {}\n실행 중인 세션 {}개는 그대로 실행돼요 / its running sessions keep running",
            one_line(&project.root),
            running_in_project(host, &project)
        );
        let target = CardTarget { project_id: Some(project.id), ..Default::default() };
        let id = project.id;
        let run = {
            let host = host.clone();
            async move {
                let archived =
                    update_project(&host.store, &ProjectUpdate { id, archived: Some(true), ..Default::default() })?;
                host.bus.changed(&[topic::PROJECTS]);
                Ok(Done::from(archived))
            }
        };
        let summary = format!("프로젝트 보관 · {}", project.name);
        let archived = cards::confirmed(host, me, CardKind::ProjectArchive, summary, Some(detail), target, run).await?;
        return Ok(project_row(store, &archived));
    }
    let name = p.name.as_deref().map(given_name).transpose()?;
    let to = p.group.as_deref().map(str::trim);
    let to = to.map(|g| if g.is_empty() { Ok(None) } else { groups::find(store, g).map(Some) }).transpose()?;
    let mut lines = Vec::new();
    if let Some(name) = &name {
        lines.push(format!("이름: {} → {name}", one_line(&project.name)));
    }
    if let Some(favorite) = p.favorite {
        lines.push(format!("즐겨찾기: {}", if favorite { "켬" } else { "끔" }));
    }
    let update = ProjectUpdate { id: project.id, name, favorite: p.favorite, ..Default::default() };
    if let Some(group) = &to {
        groups::place(host, &project, group.as_ref())?;
        let name = group.as_ref().map_or("없음".into(), |g| one_line(&g.name));
        lines.push(format!("그룹: {name}"));
    }
    let changed = update_project(store, &update)?;
    host.bus.changed(&[topic::PROJECTS]);
    let target = CardTarget { project_id: Some(project.id), ..Default::default() };
    let summary = format!("프로젝트 수정 · {}", changed.name);
    cards::record(host, me, CardKind::ProjectUpdate, summary, Some(lines.join("\n")), target)?;
    Ok(project_row(store, &changed))
}

/// The project's default workspace, which a worktree is split from.
fn default_workspace(store: &Store, project: &Project) -> Result<Workspace, RpcError> {
    refs::workspaces_in_reach(store, project.id)?.into_iter().find(|w| w.kind == WorkspaceKind::Default).ok_or_else(
        || RpcError::not_found("이 프로젝트의 기본 공간을 찾을 수 없어요 / the project has no default workspace"),
    )
}

const BRANCH_CHARACTERS: &str =
    "branch 이름에 보이지 않거나 쓸 수 없는 글자가 있어요 / the branch name has characters that cannot be shown";

fn branch_exists(branch: &str) -> RpcError {
    RpcError::new(codes::CONFLICT, format!("이미 있는 branch예요 / the branch already exists: {}", one_line(branch)))
}

/// Split a worktree off the project's default workspace: no uncommitted changes go along and no
/// CLI starts. The card is for a worktree that exists, and can be undone while it is untouched.
async fn worktree_new(host: &Arc<Host>, me: SessionId, p: WorktreeNew) -> Result<WorkspaceRow, RpcError> {
    let store = &host.store;
    let project = refs::find_project(store, &p.project)?;
    let source = default_workspace(store, &project)?;
    let branch = p.branch.trim().to_string();
    if branch.is_empty() {
        return Err(RpcError::invalid("branch 이름이 비었어요 / the branch name is empty"));
    }
    if one_line(&branch) != branch {
        return Err(RpcError::invalid(BRANCH_CHARACTERS));
    }
    if worktree::plan(host, source.id).await?.branches.contains(&branch) {
        return Err(branch_exists(&branch));
    }
    let name = branch.replace('/', "-");
    let create = Create {
        workspace_id: source.id,
        name: name.clone(),
        branch: branch.clone(),
        base: None,
        use_existing_branch: false,
        path: None,
        carry_changes: false,
        tool: None,
        cols: 0,
        rows: 0,
    };
    let out = worktree::create(host, create).await?;
    let failed = out.steps.iter().find(|s| s.state == StepState::Failed).and_then(|s| s.message.clone());
    let mut note = None;
    let made = match out.workspace {
        Some(made) => made,
        None => {
            let folder = out.steps.iter().find(|s| s.kind == StepKind::CreateWorktree && s.state == StepState::Done);
            let Some(folder) = folder.and_then(|s| s.message.clone()) else {
                let why = failed.unwrap_or_else(|| "알 수 없는 이유".into());
                return Err(RpcError::invalid(format!(
                    "worktree를 만들지 못했어요 / could not create the worktree: {}",
                    one_line(&why)
                )));
            };
            // The folder and the branch exist; only its record is missing. Link it as `create`
            // does, from where the new folder starts.
            let base = git(Path::new(&folder), &["rev-parse", "HEAD"]).await.unwrap_or_default();
            match worktree::link(host, &source, &folder, &name, &base) {
                Ok(linked) => {
                    host.bus.changed(&[topic::PROJECTS, topic::WORKSPACES]);
                    note = Some("기록이 한 번 실패해 다시 연결했어요");
                    linked
                }
                _ => {
                    let why = one_line(&failed.unwrap_or_default());
                    let left = format!("폴더 {} 와 branch {branch}", one_line(&folder));
                    let detail = format!("worktree는 만들었지만 기록하지 못했어요: {why}\n{left}는 남아 있어요");
                    let summary = format!("worktree 만들기 · {} · {branch}", project.name);
                    let target = CardTarget { project_id: Some(project.id), ..Default::default() };
                    cards::record(host, me, CardKind::WorktreeNew, summary, Some(detail), target)?;
                    return Err(RpcError::invalid(format!(
                        "worktree는 만들었지만 기록하지 못했어요 / made, but not recorded: {left} / left in place ({why})"
                    )));
                }
            }
        }
    };
    let mut detail = format!("폴더: {}\nbranch: {branch}", one_line(&made.path));
    if let Some(note) = note {
        detail.push_str(&format!("\n{note}"));
    }
    let summary = format!("worktree 만들기 · {} · {branch}", project.name);
    cards::record(host, me, CardKind::WorktreeNew, summary, Some(detail), folder_target(&project, &made))?;
    Ok(workspace_row(store, &project, &made))
}

/// What stops a worktree from being removed by the assistant: the same for the check before the
/// card and the one after the person allowed it, since files may change in between.
async fn removable(host: &Arc<Host>, id: uuid::Uuid) -> Result<RemoveCheck, RpcError> {
    let check = worktree::remove_check(host, id).await?;
    if !check.removable {
        return Err(RpcError::invalid(check.reason.clone().unwrap_or_default()));
    }
    if !check.dirty.is_empty() || check.untracked > 0 {
        return Err(RpcError::new(
            codes::CONFLICT,
            "바뀌었거나 추적하지 않는 파일이 있어 지우지 않았어요 / it has changed or untracked files, so it was not removed",
        ));
    }
    if !check.running.is_empty() {
        return Err(RpcError::new(
            codes::CONFLICT,
            format!(
                "이 공간에서 실행 중인 세션 {}개를 먼저 종료해 주세요 / end the {} running sessions in it first",
                check.running.len(),
                check.running.len()
            ),
        ));
    }
    Ok(check)
}

/// What a removal is about to delete, as the person is shown it and as it has to be again once
/// they allow it.
#[derive(PartialEq)]
struct Inspected {
    branch: Option<String>,
    head: Option<String>,
    /// What git ignores: removed with the folder though no commit has it.
    ignored: Vec<String>,
}

async fn inspect(host: &Arc<Host>, id: uuid::Uuid) -> Result<(RemoveCheck, Inspected), RpcError> {
    let check = removable(host, id).await?;
    let dir = Path::new(&check.path);
    let mut seen = Inspected { branch: check.branch.clone(), head: None, ignored: Vec::new() };
    if check.path_exists {
        let conflict = |why: &str| RpcError::new(codes::CONFLICT, why.to_string());
        // The check above reads "cannot tell" as clean; this one does not.
        match worktree::changes(dir).await {
            Ok(changes) if changes.is_empty() => {}
            Ok(_) => return Err(conflict("바뀌었거나 추적하지 않는 파일이 있어 지우지 않았어요")),
            Err(_) => {
                return Err(conflict(
                    "파일을 확인하지 못해 지우지 않았어요 / cannot list its files, so nothing was removed",
                ));
            }
        }
        seen.head = git(dir, &["rev-parse", "HEAD"]).await.ok();
        seen.ignored = worktree::ignored(dir).await.map_err(|_| {
            conflict(
                "무시된 파일을 확인하지 못해 지우지 않았어요 / cannot list the ignored files, so nothing was removed",
            )
        })?;
        if seen.branch.is_none() && seen.head.is_some() {
            // Commits no branch and no remote has are lost with the folder.
            let own =
                git(dir, &["rev-list", "--count", "HEAD", "--not", "--branches", "--remotes"]).await.map_err(|_| {
                    conflict("커밋을 확인하지 못해 지우지 않았어요 / cannot check its commits, so nothing was removed")
                })?;
            if own.trim() != "0" {
                return Err(conflict(
                    "branch 없는 커밋이 있어 지우지 않았어요. 창에서 확인해 주세요 / it has commits on no branch; look at it in the window",
                ));
            }
        }
    }
    Ok((check, seen))
}

/// Remove a worktree's folder (never with force). Files git ignores go with it, so the card names
/// them; the branch and its commits stay.
async fn worktree_remove(host: &Arc<Host>, me: SessionId, target: &str) -> Result<(), RpcError> {
    let (project, space) = refs::find_workspace(&host.store, target)?;
    let (check, shown) = inspect(host, space.id).await?;
    let mut detail = format!("폴더: {}", one_line(&check.path));
    if let Some(branch) = &shown.branch {
        detail.push_str(&format!("\nbranch: {}", one_line(branch)));
        detail.push_str("\nbranch와 커밋은 그대로 남아요 / the branch and its commits stay");
    }
    if let Some(unpushed) = check.unpushed {
        detail.push_str(&format!("\n올리지 않은 커밋 {unpushed}개"));
    }
    if !shown.ignored.is_empty() {
        detail.push_str(&format!("\n폴더와 함께 지워지는, git이 무시하는 파일·폴더 {}개:", shown.ignored.len()));
        for name in &shown.ignored {
            detail.push_str(&format!("\n- {}", one_line(name)));
        }
    }
    // A card shows all of what the person allows, or nothing is asked.
    if cards::shown(&detail).len() > cards::MAX_DETAIL {
        return Err(RpcError::new(
            codes::CONFLICT,
            format!(
                "지워질 무시된 파일·폴더가 {}개로 너무 많아 카드에 다 보여 줄 수 없어요. 창에서 worktree를 지워 주세요 / too many ignored files to show on a card; remove the worktree in the window",
                shown.ignored.len()
            ),
        ));
    }
    let summary = format!("worktree 지우기 · {} · {}", project.name, space.name);
    let id = space.id;
    let run = {
        let host = host.clone();
        async move {
            // Files may have changed while the card waited: only what the person was shown goes.
            if inspect(&host, id).await?.1 != shown {
                return Err(RpcError::new(
                    codes::CONFLICT,
                    "카드에 보여 준 것과 달라져 지우지 않았어요 / it changed since the card was shown, so nothing was removed",
                ));
            }
            worktree::remove(&host, Remove { workspace_id: id, force: false }).await?;
            Ok(Done::from(()))
        }
    };
    cards::confirmed(host, me, CardKind::WorktreeRemove, summary, Some(detail), folder_target(&project, &space), run)
        .await
}
