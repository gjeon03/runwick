//! Who may call the `ctl` methods: the assistant, and nobody else. This is the boundary of the
//! whole feature, since these methods reach every project.

use crate::host::{Client, Ctx, Host};
use crate::router::Router;
use crate::{collab, sessions};
use runwick_core::api::sessions::SessionId;
use runwick_core::rpc::{Method, RpcError, codes};
use std::future::Future;

const ONLY_THE_ASSISTANT: &str = "Runwick 비서에서만 쓸 수 있어요 / only the Runwick assistant can use this";

/// The assistant session this connection comes from. Only the connecting process decides: it
/// must run inside the terminal of an assistant's live run. A session token is not enough (other
/// programs of the same user can read it from the run's environment), so a connection whose
/// process is unknown is refused; so is a window. Anything that cannot be read is a refusal too.
pub fn assistant_caller(host: &Host, client: &Client) -> Result<SessionId, RpcError> {
    collab::peer_session(host, client)
        .and_then(|id| sessions::session_record(&host.store, id).ok())
        .filter(|s| super::is_assistant(&host.store, s))
        .map(|s| s.id)
        .ok_or_else(|| RpcError::new(codes::DENIED, ONLY_THE_ASSISTANT))
}

/// Register a `ctl` method. Every one goes through here: the gate runs before the parameters
/// are read, and the handler gets the calling assistant's session id.
pub fn add<M, F, Fut>(r: &mut Router, f: F)
where
    M: Method,
    F: Fn(Ctx, SessionId, M::Params) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<M::Output, RpcError>> + Send + 'static,
{
    r.add_guarded::<M, _, _, _, _>(|ctx: &Ctx| assistant_caller(&ctx.host, &ctx.client), f);
}
