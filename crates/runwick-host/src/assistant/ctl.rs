//! The `ctl` methods: what the assistant does to Runwick. Register each through [`gate::add`].

use super::{gate, refs};
use crate::host::{Ctx, Host};
use crate::router::Router;
use runwick_core::api::assistant::{EVENT_SHOW, ShowRequest};
use runwick_core::api::ctl::*;
use runwick_core::rpc::{RpcError, to_value};

pub fn register(r: &mut Router) {
    gate::add::<CtlWhere, _, _>(r, |ctx: Ctx, _me, _: ()| async move { current(&ctx.host) });
    gate::add::<CtlShow, _, _>(r, |ctx: Ctx, _me, p: Target| async move { show(&ctx.host, &p.target) });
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
