//! An agent's `--split` waits for the person: a worktree takes a lot of disk space, so none is made
//! before a window allows it (unless everything is allowed, `Prefs::ask_first`). Kept in memory; after a restart the agent's command asks again.

use super::{changed, denied, rt};
use crate::host::{Client, Host};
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

const USED: &str = "같은 명령이 이미 이 요청으로 폴더를 만들었거나 요청이 끝났어요. runwick workers로 확인하세요 / the same command already used this request, or it ended: check with runwick workers";

struct Asked {
    ask: SplitAsk,
    answer: Option<bool>,
    /// Commands that wait for the answer right now.
    waiting: usize,
    /// A waiting command has read the refusal; the others still have to.
    read: bool,
}

/// Requests with the person's answer, until the commands that asked have read it.
#[derive(Default)]
pub struct Asks(Mutex<Vec<Asked>>);

impl Asks {
    fn lock(&self) -> MutexGuard<'_, Vec<Asked>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The answer for `id`: every waiting command hears a refusal, one of them may go ahead.
    fn take_answer(&self, id: Uuid) -> Result<Option<()>, RpcError> {
        let mut all = self.lock();
        let at = all.iter().position(|a| a.ask.id == id).ok_or_else(|| RpcError::new(codes::BUSY, USED))?;
        match all[at].answer {
            None => Ok(None),
            Some(true) => {
                all.remove(at);
                Ok(Some(()))
            }
            Some(false) => {
                all[at].read = true;
                Err(denied(REFUSED))
            }
        }
    }
}

/// A command that waits; it stops waiting when this is dropped.
struct Waiting<'a>(&'a Asks, Uuid);

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        let mut all = self.0.lock();
        if let Some(at) = all.iter().position(|a| a.ask.id == self.1) {
            all[at].waiting -= 1;
            if all[at].read && all[at].waiting == 0 {
                all.remove(at);
            }
        }
    }
}

/// Returns once the person allowed `parent` to work on `branch` in a worktree of its own. A
/// command that asks again for the same branch goes on with the request that is already there.
/// Once `client` is gone (the command was killed) the answer is left for that next command.
pub(super) async fn ask(
    host: &Arc<Host>,
    client: &Client,
    parent: SessionId,
    branch: &str,
    title: String,
) -> Result<(), RpcError> {
    let rt = rt(host);
    let mut rx = rt.subscribe();
    let (id, new) = {
        let mut all = rt.split_asks.lock();
        match all.iter_mut().find(|a| a.ask.parent_id == parent && a.ask.branch == branch) {
            Some(a) => {
                a.waiting += 1;
                (a.ask.id, false)
            }
            None => {
                let ask = SplitAsk {
                    id: Uuid::now_v7(),
                    parent_id: parent,
                    branch: branch.into(),
                    title,
                    created_at: runwick_core::now(),
                };
                let id = ask.id;
                all.push(Asked { ask, answer: None, waiting: 1, read: false });
                (id, true)
            }
        }
    };
    let _waiting = Waiting(&rt.split_asks, id);
    if new {
        changed(host);
    }
    let deadline = Instant::now() + WAIT;
    loop {
        rx.borrow_and_update();
        if client.is_gone() {
            return Err(RpcError::new(codes::BUSY, NO_ANSWER));
        }
        if rt.split_asks.take_answer(id)?.is_some() {
            return Ok(());
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(RpcError::new(codes::BUSY, NO_ANSWER));
        }
        tokio::select! {
            _ = client.gone() => {}
            _ = tokio::time::timeout(left, rx.changed()) => {}
        }
    }
}

pub(super) fn answer(host: &Arc<Host>, p: AnswerSplit) -> Result<(), RpcError> {
    {
        let rt = rt(host);
        let mut all = rt.split_asks.lock();
        let open = all.iter_mut().find(|a| a.ask.id == p.id && a.answer.is_none());
        open.ok_or_else(|| RpcError::not_found("이미 답했거나 없어진 요청이에요"))?.answer = Some(p.allow);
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
    all.retain(|a| runs(a.ask.parent_id));
    all.iter().filter(|a| a.answer.is_none()).map(|a| a.ask.clone()).collect()
}
