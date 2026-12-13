//! What the assistant says to a session that runs (`ctl.send`), and waiting for the answer
//! (`ctl.wait`).
//!
//! A worker of the assistant gets its follow-up through `collab`, which delivers it when the worker
//! is free. Into any other session the text is typed, and Enter after it. In the wrong place that
//! answers a CLI's question for permission, so it happens only where [`engine::blocked`] and the
//! screen of that very moment let it, and what is on the card is all that is typed.

use super::sessions::{Filtered, about, busy, row_of, session_target, state_of};
use super::{begins_with_words, is_mine};
use crate::assistant::cards::{self, Done};
use crate::assistant::{gate, refs};
use crate::collab::engine::{self, Blocked};
use crate::collab::{self, Caller};
use crate::host::{Client, Ctx, Host};
use crate::router::Router;
use crate::sessions::Untyped;
use runwick_core::api::assistant::CardKind;
use runwick_core::api::collab::{RequestId, SendTo, Source};
use runwick_core::api::ctl::*;
use runwick_core::api::sessions::{Session, SessionId};
use runwick_core::rpc::{RpcError, codes};
use std::sync::Arc;
use std::time::{Duration, Instant};

const MAX_WAIT_SECS: u32 = 3600;

pub(super) fn register(r: &mut Router) {
    gate::add::<CtlSend, _, _>(r, |ctx: Ctx, me, p: SendText| async move { send(&ctx.host, me, p).await });
    gate::add::<CtlWait, _, _>(r, |ctx: Ctx, me, p: WaitTurn| async move { wait(&ctx.host, &ctx.client, me, p).await });
}

async fn send(host: &Arc<Host>, me: SessionId, p: SendText) -> Result<Sent, RpcError> {
    let s = refs::find_session(&host.store, &p.target)?;
    let state = state_of(host.sessions.live(host, s.id).as_ref());
    let mut head: Vec<String> = about(host, &s, state)?.lines().map(str::to_string).collect();
    head.push("보낼 글:".into());
    let Filtered { detail, text, .. } = Filtered::new(&head, Some(&p.text))?;
    let text = text.unwrap_or_default();
    if s.tool.is_agent() {
        begins_with_words(&text)?;
    } else if text.contains(['\n', '\t']) {
        return Err(one_line_only());
    }
    let (summary, target) = (format!("메시지 보내기 · {}", s.title), session_target(&s));
    let record = |error: Option<&str>| {
        let (summary, detail) = (summary.clone(), Some(detail.clone()));
        match error {
            None => cards::record(host, me, CardKind::Send, summary, detail, target.clone()),
            Some(e) => cards::record_failed(host, me, CardKind::Send, summary, detail, target.clone(), e),
        }
    };

    let mut receipt = None;
    if s.tool.is_agent() && s.parent_id == Some(me) {
        let follow_up =
            SendTo { worker_id: s.id, parent_id: Some(me), prompt: text, now: false, key: None, source: Source::Agent };
        receipt = Some(collab::send(host, Caller::Session(me), follow_up)?.receipt());
        record(None).map_err(without_card)?;
    } else if s.tool.is_agent() && is_mine(&host.store, me, s.id)? {
        match type_in(host, &s, &text).await {
            Ok(()) => {}
            Err(NotSent { error, left: false }) => return Err(error),
            // Something changed there all the same.
            Err(NotSent { error, left: true }) => {
                record(Some(&error.message)).ok();
                return Err(error);
            }
        }
        record(None).map_err(without_card)?;
    } else {
        may_type(host, &s, &text)?;
        let run = {
            let (host, s) = (host.clone(), s.clone());
            async move {
                // The card may have waited for minutes.
                if refs::session_in_reach(&host.store, s.id)?.is_none() {
                    return Err(RpcError::not_found(
                        "세션이 없어져 보내지 않았어요 / the session is gone, so nothing was sent",
                    ));
                }
                type_in(&host, &s, &text).await.map_err(|e| e.error)?;
                Ok(Done::from(()))
            }
        };
        cards::confirmed(host, me, CardKind::Send, summary, Some(detail), target, run).await?;
    }
    Ok(Sent { session: row_of(host, me, s.id)?, receipt })
}

fn without_card(e: RpcError) -> RpcError {
    let message =
        format!("글은 보냈지만 카드를 남기지 못했어요 / it was sent, but its card could not be stored: {}", e.message);
    RpcError { message, ..e }
}

/// Why a text did not go out.
struct NotSent {
    error: RpcError,
    /// It was typed and stands in the input line, without Enter.
    left: bool,
}

/// Type `text` into a session and press Enter. The engine delivers under the same lock, so that
/// two texts never mix, and it is held from the check to Enter. Call it without any other lock
/// (see `assistant::Runtime`).
async fn type_in(host: &Arc<Host>, s: &Session, text: &str) -> Result<(), NotSent> {
    let nothing = |error| NotSent { error, left: false };
    let rt = engine::of(host);
    let _assign = rt.assign.lock().await;
    may_type(host, s, text).map_err(nothing)?;
    host.sessions.paste_whole(s.id, text).map_err(|why| nothing(untyped(why)))?;
    tokio::time::sleep(rt.timing.enter_delay).await;
    // From before Enter: whatever the CLI says of its answer comes later.
    let at = runwick_core::now();
    host.sessions.press_enter(s.id).map_err(|why| NotSent { error: no_enter(why), left: true })?;
    host.assistant.note_sent(s.id, at);
    Ok(())
}

/// Whether `text` may be typed into a session now and arrives as it is.
fn may_type(host: &Arc<Host>, s: &Session, text: &str) -> Result<(), RpcError> {
    let live = host.sessions.live(host, s.id);
    match engine::blocked(host, &engine::of(host).timing, s.id, s.tool, live.as_ref()) {
        Some(why) => Err(not_now(why)),
        None => host.sessions.takes_whole(s.id, text).map_err(untyped),
    }
}

fn one_line_only() -> RpcError {
    RpcError::invalid(
        "이 세션에는 탭 없이 한 줄만 보낼 수 있어요 / this session takes a single line: no line breaks and no tabs",
    )
}

/// In the host's own words: what the screen says stays there.
fn not_now(why: Blocked) -> RpcError {
    busy(match why {
        Blocked::NotRunning => {
            return RpcError::invalid("실행 중이 아니어서 보내지 않았어요 / it is not running, so nothing was sent");
        }
        Blocked::Starting => {
            "CLI가 시작하는 중이라 보내지 않았어요. 잠시 뒤에 다시 보내 주세요 / the CLI is still starting, so nothing was sent; send it again in a moment"
        }
        Blocked::Asks => {
            "세션이 사람의 답을 기다리고 있어 보내지 않았어요. 사람이 창에서 답해야 해요 / the session asks the person something, so nothing was sent; only the person can answer, in the window"
        }
        Blocked::PersonTypes => {
            "사람이 그 세션에 입력하고 있어 보내지 않았어요 / the person is typing there, so nothing was sent"
        }
        Blocked::UnsentLine => {
            "입력줄에 아직 보내지 않은 글이 있어 보내지 않았어요. 사람이 보내거나 지워야 해요 / there is an unsent line in its input, so nothing was sent; the person has to send or clear it"
        }
        Blocked::Works => {
            "세션이 일하는 중이라 보내지 않았어요. runwick ctl wait로 기다린 뒤 보내 주세요 / the session is working, so nothing was sent; wait for it with runwick ctl wait"
        }
        Blocked::Job => {
            "셸에서 다른 프로그램이 실행 중이라 보내지 않았어요 / another program runs in the shell, so nothing was sent"
        }
        Blocked::NoPrompt => {
            "입력을 기다리는 화면이 아니어서 보내지 않았어요. 사람이 창에서 확인해야 해요 / its screen does not wait for input, so nothing was sent; the person has to look at it in the window"
        }
    })
}

fn untyped(why: Untyped) -> RpcError {
    match why {
        Untyped::NotRunning => not_now(Blocked::NotRunning),
        Untyped::Asks => not_now(Blocked::Asks),
        Untyped::PersonTypes => not_now(Blocked::PersonTypes),
        Untyped::OneLineOnly => one_line_only(),
    }
}

/// The text was typed, and Enter was not pressed.
fn no_enter(why: Untyped) -> RpcError {
    busy(match why {
        Untyped::PersonTypes => {
            "사람이 입력하기 시작해 Enter를 누르지 않았어요. 글은 입력줄에 남아 있어요 / the person began to type, so Enter was not pressed; the text is left in the input line"
        }
        Untyped::NotRunning => {
            "글을 입력하는 사이에 실행이 끝나 보내지 못했어요 / the run ended while the text was typed, so it was not sent"
        }
        Untyped::Asks | Untyped::OneLineOnly => {
            "세션이 사람에게 묻기 시작해 Enter를 누르지 않았어요. 글은 입력줄에 남아 있어요 / the session began to ask the person something, so Enter was not pressed; the text is left in the input line"
        }
    })
}

/// Wait until a session is done with what it was told last, or needs the person. Holds no lock,
/// and ends with the connection that asked.
async fn wait(host: &Arc<Host>, client: &Client, me: SessionId, p: WaitTurn) -> Result<Waited, RpcError> {
    let s = refs::find_session(&host.store, &p.target)?;
    if !s.tool.is_agent() {
        return Err(RpcError::invalid("셸은 기다릴 수 없어요 / a shell has no turn to wait for"));
    }
    let deadline = Instant::now() + Duration::from_secs(p.timeout_secs.clamp(1, MAX_WAIT_SECS).into());
    let work = if s.parent_id == Some(me) { collab::open_work(host, s.id)? } else { None };
    let tick = engine::of(host).timing.tick;
    let timed_out = loop {
        if is_over(host, s.id, work)? {
            break false;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break true;
        }
        tokio::select! {
            () = tokio::time::sleep(left.min(tick)) => {}
            () = client.gone() => return Err(RpcError::new(codes::DISCONNECTED, "nobody waits any more")),
        }
    };
    Ok(Waited { session: row_of(host, me, s.id)?, timed_out })
}

/// `work` is what a worker of the assistant had open when the wait began.
fn is_over(host: &Arc<Host>, id: SessionId, work: Option<RequestId>) -> Result<bool, RpcError> {
    let live = host.sessions.live(host, id);
    let state = state_of(live.as_ref());
    let Some(live) = live.filter(|_| !matches!(state, SessionState::Stopped | SessionState::Waiting)) else {
        return Ok(true);
    };
    if let Some(work) = work {
        return collab::is_finished_or_stuck(host, work);
    }
    Ok(match host.assistant.last_sent(id) {
        _ if state == SessionState::Starting => false,
        Some(at) => engine::turn_is_over(host, &engine::of(host).timing, id, at, &live),
        None => state == SessionState::Idle,
    })
}
