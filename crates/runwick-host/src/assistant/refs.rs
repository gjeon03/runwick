//! References to places, as `runwick ctl` prints and accepts them: `p:<project>`,
//! `w:<project>/<workspace>`, `s:<id>`, `n:<id>`.
//!
//! A reference reaches only what the assistant may work with on this computer. Assistant
//! projects, anything archived, projects and workspaces of another device, conversations synced
//! from another computer and closed tabs are not found, like places that do not exist. A reference that fits several places is refused
//! with the list of them; the host never picks one. Reading a record reaches further
//! ([`find_record`]).

use crate::collab::plain;
use crate::notes;
use crate::projects::{get_project, get_workspace, list_projects, list_workspaces};
use crate::sessions::session_record;
use crate::store::{Store, db_err};
use crate::sync::kinds::projects::is_unlinked;
use runwick_core::api::ctl::Place;
use runwick_core::api::notes::Note;
use runwick_core::api::projects::{Project, ProjectId, ProjectKind, Workspace, WorkspaceId, WorkspaceKind};
use runwick_core::api::sessions::{Session, SessionId, Tool};
use runwick_core::paths;
use runwick_core::rpc::{RpcError, codes};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// Places named in an ambiguous answer, at most.
const MAX_CANDIDATES: usize = 5;

const NO_PROJECT: &str = "프로젝트를 찾을 수 없어요 / no such project";
const NO_WORKSPACE: &str = "작업 공간을 찾을 수 없어요 / no such workspace";
const NO_SESSION: &str = "세션을 찾을 수 없어요 / no such session";
const NO_NOTE: &str = "메모를 찾을 수 없어요 / no such note";
const PROJECT_BY_FOLDER: &str =
    "이름 대신 폴더로 고를 수 있어요 (p:<폴더>) / a folder picks one instead of the name (p:<folder>)";
const WORKSPACE_BY_FOLDER: &str =
    "이름 대신 폴더로 고를 수 있어요 (w:<폴더>) / a folder picks one instead of the name (w:<folder>)";
const BY_FULL_ID: &str = "전체 ID로 고를 수 있어요 / the full id picks one";

pub fn project_ref(p: &Project) -> String {
    format!("p:{}", line(&p.name))
}

pub fn workspace_ref(p: &Project, w: &Workspace) -> String {
    format!("w:{}/{}", line(&p.name), line(&w.name))
}

pub fn session_ref(id: SessionId) -> String {
    format!("s:{}", tail(id))
}

pub fn note_ref(id: Uuid) -> String {
    format!("n:{}", tail(id))
}

/// A project as a command prints it, and what leads back to it: the name or the folder, whichever
/// resolves to this very project (the folder first where the filter changed the name), else the
/// full id. The printed text is filtered in every case.
pub fn project_place(store: &Store, p: &Project) -> Place {
    let (name, folder) = (project_ref(p), format!("p:{}", folder_label(&p.root)));
    let own = |text: &str| find_project(store, text).is_ok_and(|found| found.id == p.id);
    let reference = leading_back(own, name_is_clean(&p.name), name, folder, format!("p:{}", p.id));
    Place { reference, label: folder_label(&p.root) }
}

/// [`project_place`] for a workspace.
pub fn workspace_place(store: &Store, p: &Project, w: &Workspace) -> Place {
    let (name, folder) = (workspace_ref(p, w), format!("w:{}", folder_label(&w.path)));
    let own = |text: &str| find_workspace(store, text).is_ok_and(|(_, found)| found.id == w.id);
    let clean = name_is_clean(&p.name) && name_is_clean(&w.name);
    let reference = leading_back(own, clean, name, folder, format!("w:{}", w.id));
    Place { reference, label: folder_label(&w.path) }
}

/// The first of the name and the folder that `own` accepts, else the id. A name the filter had to
/// change is not what the person typed, so the folder comes first then.
fn leading_back(own: impl Fn(&str) -> bool, clean: bool, name: String, folder: String, id: String) -> String {
    let (first, second) = if clean { (name, folder) } else { (folder, name) };
    [first, second].into_iter().find(|text| own(text)).unwrap_or(id)
}

fn name_is_clean(name: &str) -> bool {
    line(name) == name.trim()
}

/// [`project_place`] for a session: the short id, or the full one where that fits several.
pub fn session_place(store: &Store, s: &Session) -> Place {
    let short = session_ref(s.id);
    let clear = find_session(store, &short).is_ok_and(|found| found.id == s.id);
    Place { reference: if clear { short } else { format!("s:{}", s.id) }, label: session_label(s) }
}

/// [`session_place`] for each of many sessions that references reach. Looking up every short id
/// on its own reads all sessions each time, so this asks once which short ids repeat.
pub fn session_places<'a>(store: &Store, all: impl Iterator<Item = &'a Session>) -> Result<Vec<Place>, RpcError> {
    let repeated: HashSet<String> = store
        .with(|c| {
            c.prepare("SELECT substr(hex(id), -8) AS tail FROM sessions GROUP BY tail HAVING COUNT(*) > 1")?
                .query_map([], |r| r.get(0))?
                .collect()
        })
        .map_err(db_err)?;
    let place = |s: &Session| match repeated.contains(&tail(s.id).to_ascii_uppercase()) {
        true => session_place(store, s),
        false => Place { reference: session_ref(s.id), label: session_label(s) },
    };
    Ok(all.map(place).collect())
}

/// What a session is called where the assistant reads it. A shell nobody named is called what a
/// program in it asked for, and text a program printed could pose as an instruction.
fn session_label(s: &Session) -> String {
    if s.tool == Tool::Shell && !s.title_user_set { Tool::Shell.label().into() } else { line(&s.title) }
}

/// A project by its name (any case) or its folder.
pub fn find_project(store: &Store, reference: &str) -> Result<Project, RpcError> {
    let all = projects_in_reach(store)?;
    let text = strip(reference, "p:");
    let by_id = Uuid::parse_str(text).ok().map(|id| all.iter().filter(|p| p.id == id).collect::<Vec<_>>());
    let hits = match by_id {
        Some(hits) if !hits.is_empty() => hits,
        _ => projects_called(&all, text),
    };
    let candidate = |p: &&Project| Place { reference: project_ref(p), label: folder_label(&p.root) };
    one_of(hits, NO_PROJECT, candidate, PROJECT_BY_FOLDER).cloned()
}

/// A workspace by its folder, or by its project and its name; without a name, the project's
/// default workspace. Both names may hold `/`, so every split is tried and every match counts.
pub fn find_workspace(store: &Store, reference: &str) -> Result<(Project, Workspace), RpcError> {
    let text = strip(reference, "w:");
    let projects = projects_in_reach(store)?;
    let places: Vec<(&Project, Workspace)> = list_workspaces(store, &Default::default())
        .map_err(db_err)?
        .into_iter()
        .filter(workspace_itself_in_reach)
        .filter_map(|w| Some((projects.iter().find(|p| p.id == w.project_id)?, w)))
        .collect();

    let folder = folder_spellings(text);
    let mut hits: Vec<&(&Project, Workspace)> = match Uuid::parse_str(text) {
        Ok(id) => places.iter().filter(|(_, w)| w.id == id).collect(),
        Err(_) => Vec::new(),
    };
    if hits.is_empty() {
        hits = places.iter().filter(|(_, w)| is_at(&w.path, &folder)).collect();
    }
    if hits.is_empty() {
        let splits = text.match_indices('/').map(|(i, _)| (&text[..i], Some(&text[i + 1..])));
        for (project, name) in std::iter::once((text, None)).chain(splits) {
            for p in projects_called(&projects, project) {
                hits.extend(places.iter().filter(|(owner, w)| {
                    owner.id == p.id && name.map_or(w.kind == WorkspaceKind::Default, |n| same_name(&w.name, n))
                }));
            }
        }
    }
    let candidate =
        |(p, w): &&(&Project, Workspace)| Place { reference: workspace_ref(p, w), label: folder_label(&w.path) };
    let (p, w) = one_of(hits, NO_WORKSPACE, candidate, WORKSPACE_BY_FOLDER)?;
    Ok(((*p).clone(), w.clone()))
}

/// A session by the last 8 digits of its id, or the whole id.
pub fn find_session(store: &Store, reference: &str) -> Result<Session, RpcError> {
    let mut hits = Vec::new();
    for id in ids_called(store, "sessions", strip(reference, "s:"))? {
        hits.extend(session_in_reach(store, id)?);
    }
    one_of(hits, NO_SESSION, |s| Place { reference: format!("s:{}", s.id), label: session_label(s) }, BY_FULL_ID)
}

/// A session whose conversation record may be read, by the last 8 digits of its id or the whole
/// id. Reading is not operating it, so unlike [`find_session`] this also reaches archived sessions
/// and closed tabs, sessions of removed worktrees and of archived projects, and conversations
/// synced from other computers. An assistant conversation is never found. Where several fit, the
/// error lists their references only: what the person named finished work stays out of it.
pub fn find_record(store: &Store, reference: &str) -> Result<Session, RpcError> {
    let mut hits = Vec::new();
    for id in ids_called(store, "sessions", strip(reference, "s:"))? {
        hits.extend(record_in_reach(store, id)?);
    }
    choose(hits, NO_SESSION, |s| format!("s:{}", s.id), BY_FULL_ID)
}

/// The session with this id, unless it is an assistant conversation (see [`find_record`]).
pub fn record_in_reach(store: &Store, id: SessionId) -> Result<Option<Session>, RpcError> {
    let Some(s) = known(session_record(store, id))? else { return Ok(None) };
    let sql = format!("SELECT {} FROM sessions s WHERE s.id = ?1", crate::assistant::CONVERSATION_SQL);
    let talk: bool = store.with(|c| c.query_row(&sql, [id], |r| r.get(0))).map_err(db_err)?;
    Ok((!talk).then_some(s))
}

/// [`session_place`] for a record: the reference leads back through [`find_record`].
pub fn record_place(store: &Store, s: &Session) -> Place {
    let short = session_ref(s.id);
    let clear = find_record(store, &short).is_ok_and(|found| found.id == s.id);
    Place { reference: if clear { short } else { format!("s:{}", s.id) }, label: session_label(s) }
}

/// A note by the last 8 digits of its id, or the whole id. The global memo has no project.
pub fn find_note(store: &Store, reference: &str) -> Result<Note, RpcError> {
    let mut hits = Vec::new();
    for id in ids_called(store, "notes", strip(reference, "n:"))? {
        let Some(note) = known(notes::get(store, id))? else { continue };
        let in_reach = match note.project_id {
            Some(p) => project_in_reach(store, p)?.is_some(),
            None => true,
        };
        if in_reach {
            hits.push(note);
        }
    }
    one_of(hits, NO_NOTE, |n| Place { reference: format!("n:{}", n.id), label: line(&n.title) }, BY_FULL_ID)
}

/// The project with this id, unless references cannot reach it.
pub fn project_in_reach(store: &Store, id: ProjectId) -> Result<Option<Project>, RpcError> {
    Ok(known(get_project(store, id))?.filter(project_itself_in_reach))
}

/// The workspace with this id and its project, unless references cannot reach one of them.
pub fn workspace_in_reach(store: &Store, id: WorkspaceId) -> Result<Option<(Project, Workspace)>, RpcError> {
    let Some(w) = known(get_workspace(store, id))?.filter(workspace_itself_in_reach) else { return Ok(None) };
    Ok(project_in_reach(store, w.project_id)?.map(|p| (p, w)))
}

/// The session with this id, unless references cannot reach it or the workspace it lives in.
pub fn session_in_reach(store: &Store, id: SessionId) -> Result<Option<Session>, RpcError> {
    let Some(s) = known(session_record(store, id))?.filter(session_itself_in_reach) else { return Ok(None) };
    let home = workspace_in_reach(store, s.workspace_id)?;
    Ok(home.filter(|(p, _)| p.id == s.project_id).map(|_| s))
}

/// A conversation synced from another computer is only a record here: it never runs or resumes
/// on this one, and the computer that ran it owns its title and archive state.
pub fn session_itself_in_reach(s: &Session) -> bool {
    !s.archived && !s.hidden && s.origin_device.is_none()
}

/// A project synced from another computer but without a folder here lives only there, like one
/// whose every workspace is a link to another device.
fn project_itself_in_reach(p: &Project) -> bool {
    p.kind == ProjectKind::Normal && !p.archived && !p.remote_only && !is_unlinked(&paths::home(), &p.root)
}

fn workspace_itself_in_reach(w: &Workspace) -> bool {
    !w.archived && w.remote.is_none()
}

pub fn projects_in_reach(store: &Store) -> Result<Vec<Project>, RpcError> {
    Ok(list_projects(store).map_err(db_err)?.into_iter().filter(project_itself_in_reach).collect())
}

/// The workspaces of `project` that references reach, in the order the store lists them.
pub fn workspaces_in_reach(store: &Store, project: ProjectId) -> Result<Vec<Workspace>, RpcError> {
    let all = list_workspaces(
        store,
        &runwick_core::api::projects::WorkspaceQuery { project_id: Some(project), ..Default::default() },
    )
    .map_err(db_err)?;
    Ok(all.into_iter().filter(workspace_itself_in_reach).collect())
}

/// Projects at the folder `text`; when there is none, those with that name. The folder comes
/// first because it is what tells two projects with one name apart.
fn projects_called<'a>(all: &'a [Project], text: &str) -> Vec<&'a Project> {
    let folder = folder_spellings(text);
    let there: Vec<&Project> = all.iter().filter(|p| is_at(&p.root, &folder)).collect();
    if there.is_empty() { all.iter().filter(|p| same_name(&p.name, text)).collect() } else { there }
}

/// Ids in `table` that `text` may mean: a whole id, or the last 8 digits of some.
fn ids_called(store: &Store, table: &'static str, text: &str) -> Result<Vec<Uuid>, RpcError> {
    if let Ok(id) = Uuid::parse_str(text) {
        return Ok(vec![id]);
    }
    if text.len() != 8 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(Vec::new());
    }
    store
        .with(|c| {
            c.prepare(&format!("SELECT id FROM {table} WHERE substr(hex(id), -8) = ?1 ORDER BY id"))?
                .query_map([text.to_ascii_uppercase()], |r| r.get(0))?
                .collect()
        })
        .map_err(db_err)
}

/// The only hit; the list of all of them when there are more.
fn one_of<T>(hits: Vec<T>, none: &str, place: impl Fn(&T) -> Place, hint: &str) -> Result<T, RpcError> {
    choose(
        hits,
        none,
        |hit| {
            let p = place(hit);
            format!("{} ({})", p.reference, p.label)
        },
        hint,
    )
}

/// [`one_of`], with each candidate shown as `line` says.
fn choose<T>(mut hits: Vec<T>, none: &str, line: impl Fn(&T) -> String, hint: &str) -> Result<T, RpcError> {
    if hits.len() < 2 {
        return hits.pop().ok_or_else(|| RpcError::not_found(none));
    }
    let mut lines = vec!["여러 개가 맞아요 / more than one matches:".to_string()];
    lines.extend(hits.iter().take(MAX_CANDIDATES).map(line));
    let more = hits.len().saturating_sub(MAX_CANDIDATES);
    if more > 0 {
        lines.push(format!("외 {more}개 / and {more} more"));
    }
    lines.push(hint.to_string());
    Err(RpcError::new(codes::CONFLICT, lines.join("\n")))
}

/// A record that does not exist is `None`; any other failure stays one.
fn known<T>(found: Result<T, RpcError>) -> Result<Option<T>, RpcError> {
    match found {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.code == codes::NOT_FOUND => Ok(None),
        Err(e) => Err(e),
    }
}

fn strip<'a>(reference: &'a str, prefix: &str) -> &'a str {
    let text = reference.trim();
    text.strip_prefix(prefix).unwrap_or(text).trim()
}

/// The end of a v7 id is random; its start is only the time it was made.
fn tail(id: Uuid) -> String {
    id.simple().to_string()[24..].to_string()
}

/// A name or title from the person's data as part of one terminal line, passed through the same
/// filter as the cards: nothing that draws nothing or turns the text around it.
pub(super) fn line(text: &str) -> String {
    super::cards::one_line(text)
}

/// The weaker form of [`line`] that [`line`] builds on, and that compares folders: a folder is
/// found by what it is called, and a filter that merges unusual names would merge two folders.
pub(super) fn single_line(text: &str) -> String {
    runwick_core::nfc::hangul(&plain(text).replace(['\n', '\t'], " "))
}

fn folder_label(path: &str) -> String {
    line(&paths::display_path(Path::new(path)))
}

fn same_name(a: &str, b: &str) -> bool {
    let fold = |s: &str| line(s).trim().to_lowercase();
    fold(a) == fold(b)
}

/// How a folder written as `/…` or `~/…` may be recorded: as written and, when it exists, with
/// its links resolved. Empty for anything else.
fn folder_spellings(text: &str) -> Vec<String> {
    let path = match text.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => paths::user_home().join(rest.trim_start_matches('/')),
        None if text.starts_with('/') => PathBuf::from(text),
        _ => return Vec::new(),
    };
    let mut out = vec![single_line(path.to_string_lossy().trim_end_matches('/'))];
    out.extend(path.canonicalize().ok().map(|p| single_line(&p.to_string_lossy())));
    out
}

fn is_at(path: &str, folder: &[String]) -> bool {
    !folder.is_empty() && folder.contains(&single_line(path))
}

#[cfg(test)]
mod tests;
