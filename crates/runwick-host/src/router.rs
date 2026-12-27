//! Method registry. Each feature module exposes `register(&mut Router)`; [`build`] wires them.

use crate::host::Ctx;
use runwick_core::rpc::{Method, RpcError, codes};
use serde_json::Value;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

pub type HandlerFuture = Pin<Box<dyn Future<Output = Result<Value, RpcError>> + Send>>;
type Handler = Arc<dyn Fn(Ctx, Value) -> HandlerFuture + Send + Sync>;

#[derive(Default, Clone)]
pub struct Router {
    map: HashMap<&'static str, Handler>,
}

impl Router {
    /// Register a method anyone [`Self::dispatch`] lets through may call. Not for a `ctl` method:
    /// those reach every project, so registering one without the assistant's gate is a
    /// programming error.
    pub fn add<M, F, Fut>(&mut self, f: F)
    where
        M: Method,
        F: Fn(Ctx, M::Params) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<M::Output, RpcError>> + Send + 'static,
    {
        assert!(!M::NAME.starts_with("ctl."), "{} must be registered through assistant::gate::add", M::NAME);
        self.add_guarded::<M, _, _, _, _>(|_: &Ctx| Ok(()), move |ctx, (), params| f(ctx, params));
    }

    /// [`Self::add`] behind `guard`, which decides before the parameters are even read: a refused
    /// caller learns nothing from them. The handler gets what the guard returned.
    pub fn add_guarded<M, G, T, F, Fut>(&mut self, guard: G, f: F)
    where
        M: Method,
        G: Fn(&Ctx) -> Result<T, RpcError> + Send + Sync + 'static,
        T: Send + 'static,
        F: Fn(Ctx, T, M::Params) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<M::Output, RpcError>> + Send + 'static,
    {
        let f = Arc::new((guard, f));
        let handler: Handler = Arc::new(move |ctx: Ctx, params: Value| {
            let f = f.clone();
            Box::pin(async move {
                let (guard, f) = &*f;
                let passed = guard(&ctx)?;
                // `()` params arrive as null; accept a missing params object for them too.
                let params: M::Params = serde_json::from_value(params.clone())
                    .or_else(|e| {
                        if params.is_object() && params.as_object().is_some_and(|o| o.is_empty()) {
                            serde_json::from_value(Value::Null)
                        } else {
                            Err(e)
                        }
                    })
                    .map_err(|e| RpcError::invalid(format!("{}: 잘못된 요청 값 ({e})", M::NAME)))?;
                let out = f(ctx, passed, params).await?;
                serde_json::to_value(out).map_err(RpcError::internal)
            }) as HandlerFuture
        });
        if self.map.insert(M::NAME, handler).is_some() {
            panic!("method registered twice: {}", M::NAME);
        }
    }

    /// Run a request. A client that is not a Runwick window (no valid window token, see
    /// `gui_token`) may call only [`allowed_without_window`] methods; everything else is refused.
    pub async fn dispatch(&self, ctx: Ctx, method: &str, params: Value) -> Result<Value, RpcError> {
        if !ctx.client.is_interactive() && !allowed_without_window(method) {
            return Err(RpcError::new(codes::DENIED, "Runwick 창에서만 할 수 있는 요청이에요"));
        }
        match self.map.get(method) {
            Some(h) => h(ctx, params).await,
            None => Err(RpcError::new(codes::UNKNOWN_METHOD, format!("알 수 없는 요청: {method}"))),
        }
    }

    pub fn has(&self, method: &str) -> bool {
        self.map.contains_key(method)
    }

    /// Every registered method.
    pub fn names(&self) -> impl Iterator<Item = &'static str> {
        self.map.keys().copied()
    }
}

/// What a client without the window token may call: the handshake, reading a session, and the
/// collaboration methods, whose handlers decide themselves who the caller is (a session proven by
/// its run's token, or nobody) and what it may do (`collab::identity`). The `ctl` methods are let
/// through to `assistant::gate`, which accepts only the assistant's own process. The menu bar is
/// started by the window and presents the token.
const WITHOUT_WINDOW: &[&str] = &[
    "host.hello",
    "host.ping",
    // What the connection is; a refused window shows why (`gui_token`).
    "host.window_status",
    // Only a window of another Runwick build may use it (checked in `gui_token`).
    "host.restart_for_update",
    "sessions.get",
    // A CLI in an ordinary terminal asks the person to take over its conversation (`import::ask`).
    // It names nothing and only makes a request appear; every other import method is a window's.
    "import.ask",
];

pub fn allowed_without_window(method: &str) -> bool {
    WITHOUT_WINDOW.contains(&method) || method.starts_with("collab.") || method.starts_with("ctl.")
}

/// All features. Add one line per feature module.
pub fn build() -> Router {
    let mut r = Router::default();
    crate::meta::register(&mut r);
    crate::gui_token::register(&mut r);
    crate::projects::register(&mut r);
    crate::sessions::register(&mut r);
    crate::tools::register(&mut r);
    crate::files::register(&mut r);
    crate::records::register(&mut r);
    crate::timeline::register(&mut r);
    crate::notes::register(&mut r);
    crate::collab::register(&mut r);
    crate::worktree::register(&mut r);
    crate::env::register(&mut r);
    crate::mcp::register(&mut r);
    crate::prefs::register(&mut r);
    crate::refresh::register(&mut r);
    crate::roles::register(&mut r);
    crate::sync::register(&mut r);
    crate::backup::register(&mut r);
    crate::devices::register(&mut r);
    crate::assistant::register(&mut r);
    crate::chat::register(&mut r);
    crate::import::register(&mut r);
    r
}

#[cfg(test)]
mod window_tests {
    use super::*;
    use runwick_core::api::{
        assistant::*, collab::*, ctl::*, env::*, files::*, host::*, notes::*, prefs::*, projects::*, sessions::*,
        sync::*,
    };

    #[test]
    fn agents_get_only_the_handshake_and_collaboration() {
        let r = build();
        for m in WITHOUT_WINDOW {
            assert!(r.has(m), "allow-listed method does not exist: {m}");
        }
        // Collaboration methods go to their own caller checks (owner-only ones included).
        for m in [CollabHold::NAME, CollabCancel::NAME, CollabAck::NAME, CollabSettingsSet::NAME] {
            assert!(allowed_without_window(m), "{m}");
        }
        // What the `runwick` CLI calls (crates/runwick/src/agent.rs).
        for m in [
            HostHello::NAME,
            SessionsGet::NAME,
            CollabIdentify::NAME,
            CollabDelegate::NAME,
            CollabGet::NAME,
            CollabList::NAME,
            CollabOverview::NAME,
            CollabReport::NAME,
            CollabSend::NAME,
            CollabWait::NAME,
        ] {
            assert!(allowed_without_window(m), "{m}");
        }
        // The assistant's methods check the calling process themselves (`assistant::gate`).
        for m in [CtlWhere::NAME, CtlShow::NAME] {
            assert!(allowed_without_window(m) && r.has(m), "{m}");
        }
        for m in [
            runwick_core::api::import::ImportFind::NAME,
            runwick_core::api::import::ImportOpen::NAME,
            runwick_core::api::import::ImportPending::NAME,
            runwick_core::api::import::ImportAccept::NAME,
            runwick_core::api::import::ImportDismiss::NAME,
            runwick_core::api::import::ImportSkill::NAME,
            runwick_core::api::import::ImportSetSkill::NAME,
            AssistantGet::NAME,
            AssistantStart::NAME,
            AssistantFocus::NAME,
            AssistantCards::NAME,
            AssistantDecide::NAME,
            AssistantUndo::NAME,
            EnvSet::NAME,
            EnvList::NAME,
            PrefsSetEditor::NAME,
            SyncConnect::NAME,
            SessionsStart::NAME,
            SessionsHandoff::NAME,
            SessionsSendDraft::NAME,
            SessionsStop::NAME,
            SessionsCloseIdleShell::NAME,
            SessionsRestart::NAME,
            SessionsRestartObserved::NAME,
            SessionsStopObserved::NAME,
            runwick_core::api::refresh::RefreshStartObserved::NAME,
            SessionsUpdate::NAME,
            SessionsAttach::NAME,
            SessionsAttachObserved::NAME,
            SessionsList::NAME,
            SessionsListPage::NAME,
            runwick_core::api::records::RecordsConversationPage::NAME,
            runwick_core::api::records::RecordsMessageTextPage::NAME,
            FilesWrite::NAME,
            ProjectsUpdate::NAME,
            ProjectsMove::NAME,
            ProjectGroupsList::NAME,
            ProjectGroupsCreate::NAME,
            ProjectGroupsUpdate::NAME,
            ProjectGroupsDelete::NAME,
            ProjectGroupsMove::NAME,
            NotesList::NAME,
            NotesGet::NAME,
            NotesCreate::NAME,
            NotesUpdate::NAME,
            NotesDelete::NAME,
            KvGet::NAME,
            KvPut::NAME,
            "devices.list",
            "backup.restore_activate",
            runwick_core::api::projects::ProjectsCreate::NAME,
        ] {
            assert!(!allowed_without_window(m), "{m}");
            assert!(r.has(m), "window-only method does not exist: {m}");
        }
    }

    #[test]
    #[should_panic(expected = "ctl.where must be registered through assistant::gate::add")]
    fn a_ctl_method_cannot_be_registered_without_the_gate() {
        Router::default().add::<CtlWhere, _, _>(|_: Ctx, _: ()| async move { Err(RpcError::internal("never called")) });
    }

    #[tokio::test]
    async fn note_routes_refuse_agents_and_return_conflicts_to_windows() {
        use crate::{
            host::{Client, Host},
            store::Store,
        };
        use std::sync::atomic::Ordering;
        use uuid::Uuid;

        let info = HostInfo {
            host_id: Uuid::now_v7(),
            device_name: "test".into(),
            version: "test".into(),
            os: "test".into(),
            arch: "test".into(),
            home: String::new(),
            started_at: runwick_core::now(),
            pid: std::process::id(),
            client_id: 0,
            build: String::new(),
        };
        let host = Host::new(info, Store::open_in_memory().unwrap());
        let (sender, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let client = Arc::new(Client::new(1, sender));
        client.set_session(Uuid::now_v7());
        let ctx = Ctx { host, client: client.clone() };
        let router = build();
        for method in [NotesList::NAME, NotesGet::NAME, NotesCreate::NAME, NotesUpdate::NAME, NotesDelete::NAME] {
            let error = router.dispatch(ctx.clone(), method, Value::Null).await.unwrap_err();
            assert_eq!(error.code, codes::DENIED, "{method}");
        }
        client.interactive.store(true, Ordering::Relaxed);
        let notes = router.dispatch(ctx.clone(), NotesList::NAME, serde_json::json!({})).await.unwrap();
        let note = &notes[0];
        let edit = serde_json::json!({ "id": note["id"], "updated_at": note["updated_at"], "body": "저장" });
        let current = router.dispatch(ctx.clone(), NotesUpdate::NAME, edit.clone()).await.unwrap();
        let conflict = router.dispatch(ctx, NotesUpdate::NAME, edit).await.unwrap_err();
        assert_eq!(conflict.code, codes::CONFLICT);
        assert_eq!(conflict.data, Some(serde_json::json!({ "current": current })));
        let wire = serde_json::to_vec(&conflict).unwrap();
        assert_eq!(serde_json::from_slice::<RpcError>(&wire).unwrap(), conflict);
    }
}
