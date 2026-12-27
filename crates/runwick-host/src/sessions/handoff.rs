//! Explicitly carry a bounded snapshot of an ended conversation into a new session.

use super::{Origin, session_info, start_session_from};
use crate::host::Ctx;
use runwick_core::api::records::{Message, Pin, PinKind, Role};
use runwick_core::api::sessions::{Continuation, HandoffSession, Session, SessionInfo, StartSession};
use runwick_core::rpc::{RpcError, codes};

const MAX_CHARS: usize = 24_000;
const CUT: &str = "…(생략)";
const HEADER: &str = "이전 대화를 이어서 시작하는 새 대화예요. 원래 대화는 그대로 이어갈 수 없어서, 아래에 일부만 옮겼어요.\n여기 없는 이전 내용이 필요하면 추측하지 말고 저에게 물어봐 주세요.";
const RECENT: &str = "\n\n## 최근 대화\n";
const FOOTER: &str = "\n\n내용을 확인했으면 이어갈 작업을 한두 줄로 정리하고 제 다음 지시를 기다려 주세요.";

/// Truncation includes its marker in the character limit, never a byte offset.
fn clip(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let keep = limit.saturating_sub(CUT.chars().count());
    text.chars().take(keep).chain(CUT.chars().take(limit)).collect()
}

fn omitted(count: usize) -> String {
    if count == 0 { String::new() } else { format!("…(앞의 메시지 {count}개 생략)\n\n") }
}

/// No IO or model calls. Messages use transcript order; pins use creation order.
pub(super) fn text(session: &Session, messages: &[Message], pins: &[Pin]) -> String {
    let mut messages: Vec<_> = messages
        .iter()
        .filter(|m| m.session_id == session.id && matches!(m.role, Role::User | Role::Assistant))
        .collect();
    messages.sort_by_key(|m| (m.seq, m.id));
    let first = messages.iter().find(|m| m.role == Role::User).copied();
    let recent: Vec<_> = messages.into_iter().filter(|m| first.is_none_or(|f| f.id != m.id)).collect();
    // Imported titles and paths need not have passed the normal input limits. Bound each
    // separately so even a huge title leaves the tool, timestamps and folder visible.
    let metadata = format!(
        "원래 세션: {} · {} · {} ~ {} · {}",
        clip(&session.title, 1_000),
        session.tool.label(),
        session.created_at.to_rfc3339(),
        session.last_active_at.max(session.ended_at).unwrap_or(session.created_at).to_rfc3339(),
        clip(&session.cwd, 2_000),
    );
    let mut out = format!(
        "{HEADER}\n\n{metadata}\n\n## 처음 요청\n{}",
        first.map(|m| clip(&m.text, 4_000)).unwrap_or_else(|| "저장된 처음 요청이 없어요.".into()),
    );
    let reserved = RECENT.chars().count() + FOOTER.chars().count() + omitted(recent.len()).chars().count();
    let mut remaining = MAX_CHARS - out.chars().count() - reserved;
    let mut pins: Vec<_> =
        pins.iter().filter(|p| p.session_id == Some(session.id) && p.kind == PinKind::Message).collect();
    pins.sort_by_key(|p| (p.created_at, p.id));
    for (index, pin) in pins.into_iter().take(10).enumerate() {
        let prefix = if index == 0 { "\n\n## 핀\n" } else { "\n\n" };
        let title = clip(&pin.title, 200);
        let overhead = prefix.chars().count() + title.chars().count() + 1;
        if remaining < overhead + CUT.chars().count() {
            break;
        }
        let block = format!("{prefix}{title}\n{}", clip(&pin.text, 2_000.min(remaining - overhead)));
        remaining -= block.chars().count();
        out.push_str(&block);
    }
    let mut blocks = Vec::new();
    for message in recent.iter().rev() {
        let label = if message.role == Role::User { "[사람]\n" } else { "[AI]\n" };
        let overhead = label.chars().count() + 2;
        if remaining < overhead + CUT.chars().count() {
            break;
        }
        let block = format!("{label}{}\n\n", clip(&message.text, 3_000.min(remaining - overhead)));
        remaining -= block.chars().count();
        blocks.push(block);
    }
    out.push_str(RECENT);
    out.push_str(&omitted(recent.len() - blocks.len()));
    for block in blocks.iter().rev() {
        out.push_str(block);
    }
    out.push_str(FOOTER);
    out
}

pub(super) async fn start(ctx: Ctx, p: HandoffSession) -> Result<SessionInfo, RpcError> {
    if !ctx.client.is_interactive() {
        return Err(RpcError::new(codes::DENIED, "Runwick 창에서만 할 수 있는 요청이에요"));
    }
    let source = session_info(&ctx.host, p.id)?;
    if source.continuation(source.live.as_ref()) != Some(Continuation::Handoff) {
        return Err(RpcError::invalid("실행이 끝나고 같은 대화를 재개할 수 없는 AI 세션의 기록을 넘길 수 있어요"));
    }
    // Continuing the assistant's conversation gives the assistant. What a worker in its folder
    // said is not the assistant's, so continuing that gives an ordinary session.
    let assistant = crate::assistant::is_assistant(&ctx.host.store, &source.session);
    let chat = crate::chat::wanted(&ctx.host.store, &source.session);
    let (messages, mut pins) = crate::records::handoff_records(&ctx.host.store, p.id)?;
    // The sync repository can add or change a pin of any session, and a pin does not say which
    // computer made it. The session that operates every project starts without them.
    if assistant {
        pins.clear();
    }
    let prompt = text(&source.session, &messages, &pins);
    start_session_from(
        ctx.host,
        StartSession {
            workspace_id: source.session.workspace_id,
            tool: source.session.tool,
            title: Some(format!("{} (이어서)", source.session.title)),
            initial_prompt: Some(prompt),
            parent_id: None,
            role: None,
            cols: p.cols,
            rows: p.rows,
            chat: false,
        },
        Origin { source: Some(p.id), assistant, chat, owner: None, import: None },
    )
    .await
}

#[cfg(test)]
mod tests;
