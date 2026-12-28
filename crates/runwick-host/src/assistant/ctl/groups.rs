//! `runwick ctl groups`, `ctl group …`, and the group of a project.

use super::super::cards::{self, Done, one_line};
use super::super::{gate, refs};
use super::given_name;
use crate::host::{Ctx, Host};
use crate::projects;
use crate::router::Router;
use crate::store::{Store, db_err};
use runwick_core::api::assistant::{CardKind, CardTarget};
use runwick_core::api::ctl::*;
use runwick_core::api::projects::{Project, ProjectGroup, ProjectGroupCreate, ProjectGroupUpdate, ProjectMove};
use runwick_core::api::sessions::SessionId;
use runwick_core::rpc::{RpcError, topic};
use std::sync::Arc;
use uuid::Uuid;

pub fn register(r: &mut Router) {
    gate::add::<CtlGroups, _, _>(r, |ctx: Ctx, _me, _: ()| async move { list(&ctx.host.store) });
    gate::add::<CtlGroupNew, _, _>(r, |ctx: Ctx, me, p: GroupNew| async move { create(&ctx.host, me, &p.name) });
    gate::add::<CtlGroupRename, _, _>(r, |ctx: Ctx, me, p: Rename| async move { rename(&ctx.host, me, p) });
    gate::add::<CtlGroupDelete, _, _>(r, |ctx: Ctx, me, p: Target| async move { delete(&ctx.host, me, p).await });
}

fn all(store: &Store) -> Result<Vec<ProjectGroup>, RpcError> {
    projects::list_groups(store).map_err(db_err)
}

fn row(store: &Store, group: &ProjectGroup) -> Result<GroupRow, RpcError> {
    let count = refs::projects_in_reach(store)?.iter().filter(|p| p.group_id == Some(group.id)).count();
    Ok(GroupRow { id: group.id, name: one_line(&group.name), projects: count })
}

fn list(store: &Store) -> Result<Vec<GroupRow>, RpcError> {
    all(store)?.iter().map(|g| row(store, g)).collect()
}

/// The name of the group a project is in, as the commands print it.
pub(super) fn name_of(store: &Store, project: &Project) -> Option<String> {
    let id = project.group_id?;
    all(store).ok()?.iter().find(|g| g.id == id).map(|g| one_line(&g.name))
}

/// A group by its name (whatever the case of its letters) or its full id. Never a guess: an unknown
/// name is answered with the names there are, and one that fits several with their ids.
pub(super) fn find(store: &Store, target: &str) -> Result<ProjectGroup, RpcError> {
    let target = target.trim();
    let groups = all(store)?;
    let id = Uuid::parse_str(target).ok();
    let same = |g: &&ProjectGroup| {
        Some(g.id) == id || one_line(&g.name).trim().to_lowercase() == one_line(target).to_lowercase()
    };
    let found: Vec<&ProjectGroup> = groups.iter().filter(same).collect();
    match found[..] {
        [one] => Ok(one.clone()),
        [] => {
            let names: Vec<String> = groups.iter().map(|g| format!("  {}", one_line(&g.name))).collect();
            let names = if names.is_empty() { "  (없음 / none)".into() } else { names.join("\n") };
            Err(RpcError::not_found(format!(
                "그런 그룹이 없어요. 있는 그룹 / no such group; the groups are:\n{names}\n새로 만들려면 / to make one: runwick ctl group new"
            )))
        }
        _ => {
            let ids: Vec<String> = found.iter().map(|g| format!("  {}  {}", g.id, one_line(&g.name))).collect();
            Err(RpcError::invalid(format!(
                "여러 그룹과 맞아요. ID로 골라 주세요 / several groups fit; use the id:\n{}",
                ids.join("\n")
            )))
        }
    }
}

/// Move a project to the end of a group, or out of its group. False when it is there already.
pub(super) fn place(host: &Host, project: &Project, group: Option<&ProjectGroup>) -> Result<bool, RpcError> {
    let to = group.map(|g| g.id);
    if project.group_id == to {
        return Ok(false);
    }
    projects::move_project(&host.store, &ProjectMove { id: project.id, group_id: to, before: None })?;
    host.bus.changed(&[topic::PROJECTS]);
    Ok(true)
}

fn told(host: &Host, me: SessionId, summary: String, detail: Option<String>) -> Result<(), RpcError> {
    cards::record(host, me, CardKind::ProjectUpdate, summary, detail, CardTarget::default()).map(|_| ())
}

fn free_name(store: &Store, name: &str, but: Option<Uuid>) -> Result<String, RpcError> {
    let name = given_name(name)?;
    let taken = |g: &ProjectGroup| Some(g.id) != but && g.name.trim().to_lowercase() == name.to_lowercase();
    if all(store)?.iter().any(taken) {
        return Err(RpcError::invalid(format!("이미 있는 그룹이에요 / the group exists already: {name}")));
    }
    Ok(name)
}

fn create(host: &Host, me: SessionId, name: &str) -> Result<GroupRow, RpcError> {
    let store = &host.store;
    let name = free_name(store, name, None)?;
    let group = projects::create_group(store, &ProjectGroupCreate { name, project: None })?;
    host.bus.changed(&[topic::PROJECTS]);
    told(host, me, format!("그룹 만들기 · {}", group.name), None)?;
    row(store, &group)
}

fn rename(host: &Host, me: SessionId, p: Rename) -> Result<GroupRow, RpcError> {
    let store = &host.store;
    let old = find(store, &p.target)?;
    let name = free_name(store, &p.title, Some(old.id))?;
    let change = ProjectGroupUpdate { id: old.id, name: Some(name), ..Default::default() };
    let group = projects::update_group(store, &change)?;
    host.bus.changed(&[topic::PROJECTS]);
    let detail = format!("이름: {} → {}", one_line(&old.name), group.name);
    told(host, me, format!("그룹 이름 바꾸기 · {}", group.name), Some(detail))?;
    row(store, &group)
}

/// Only the group goes: its projects stay, outside of any group.
async fn delete(host: &Arc<Host>, me: SessionId, p: Target) -> Result<(), RpcError> {
    let group = find(&host.store, &p.target)?;
    let GroupRow { name, projects: count, .. } = row(&host.store, &group)?;
    let run = {
        let host = host.clone();
        async move {
            projects::delete_group(&host.store, group.id)?;
            host.bus.changed(&[topic::PROJECTS]);
            Ok(Done::from(()))
        }
    };
    let detail = format!("프로젝트 {count}개는 ‘그룹 없음’으로 옮겨요 / its projects stay, without a group");
    let (kind, summary) = (CardKind::ProjectUpdate, format!("그룹 삭제 · {name}"));
    cards::confirmed(host, me, kind, summary, Some(detail), CardTarget::default(), run).await
}
