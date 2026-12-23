//! An agent's `--split` waits for the person: a worktree takes a lot of disk space, so none is made
//! before a window allows it. Kept in memory; after a restart the agent's command asks again.

use super::{changed, denied, rt};
use crate::host::Host;
use runwick_core::api::collab::{AnswerSplit, SplitAsk};
use runwick_core::api::sessions::SessionId;
use runwick_core::rpc::{RpcError, codes};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Shorter than the time the CLIs give a command (two minutes in Claude Code).
const WAIT: Duration = Duration::from_secs(90);

const REFUSED: &str = "사용자가 폴더 분리를 허용하지 않았어요. --split 없이 같은 폴더에서 맡기거나 직접 하세요 / the person refused a separate folder: delegate without --split (one after another if parts change the same files) or do it yourself";
const NO_ANSWER: &str = "사용자가 아직 답하지 않았어요. 다른 일을 하고 같은 명령을 나중에 다시 실행하세요 / the person has not answered yet: do other work and run the same command again later";

/// Requests with the person's answer, until the command that asked has read it.
#[derive(Default)]
pub struct Asks(Mutex<Vec<(SplitAsk, Option<bool>)>>);

impl Asks {
    fn lock(&self) -> MutexGuard<'_, Vec<(SplitAsk, Option<bool>)>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The answer for `id`, forgotten once it is read.
    fn take_answer(&self, id: Uuid) -> Option<bool> {
        let mut all = self.lock();
        let at = all.iter().position(|(a, answer)| a.id == id && answer.is_some())?;
        all.remove(at).1
    }
}

/// Returns once the person allowed `parent` to work on `branch` in a worktree of its own. A
/// command that asks again for the same branch goes on with the request that is already there.
pub(super) async fn ask(host: &Arc<Host>, parent: SessionId, branch: &str, title: String) -> Result<(), RpcError> {
    let rt = rt(host);
    let mut rx = rt.subscribe();
    let (id, new) = {
        let mut all = rt.split_asks.lock();
        match all.iter().find(|(a, _)| a.parent_id == parent && a.branch == branch) {
            Some((a, _)) => (a.id, false),
            None => {
                let ask = SplitAsk {
                    id: Uuid::now_v7(),
                    parent_id: parent,
                    branch: branch.into(),
                    title,
                    created_at: runwick_core::now(),
                };
                let id = ask.id;
                all.push((ask, None));
                (id, true)
            }
        }
    };
    if new {
        changed(host);
    }
    let deadline = Instant::now() + WAIT;
    loop {
        rx.borrow_and_update();
        match rt.split_asks.take_answer(id) {
            Some(true) => return Ok(()),
            Some(false) => return Err(denied(REFUSED)),
            None => {}
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(RpcError::new(codes::BUSY, NO_ANSWER));
        }
        let _ = tokio::time::timeout(left, rx.changed()).await;
    }
}

pub(super) fn answer(host: &Arc<Host>, p: AnswerSplit) -> Result<(), RpcError> {
    {
        let rt = rt(host);
        let mut all = rt.split_asks.lock();
        let open = all.iter_mut().find(|(a, answer)| a.id == p.id && answer.is_none());
        open.ok_or_else(|| RpcError::not_found("이미 답했거나 없어진 요청이에요"))?.1 = Some(p.allow);
    }
    changed(host);
    Ok(())
}

/// What waits for an answer. A request ends with the run whose agent asked.
pub(super) fn open(host: &Arc<Host>) -> Vec<SplitAsk> {
    use runwick_core::api::sessions::Phase;
    let runs = |id| host.sessions.live(host, id).is_some_and(|l| matches!(l.phase, Phase::Starting | Phase::Running));
    let rt = rt(host);
    let mut all = rt.split_asks.lock();
    all.retain(|(a, _)| runs(a.parent_id));
    all.iter().filter(|(_, answer)| answer.is_none()).map(|(a, _)| a.clone()).collect()
}
