//! Reading conversation records (`ctl.read`, `ctl.search`). Reading is not operating a session,
//! so finished work is found too ([`refs::find_record`]), and neither asks the person.
//!
//! What the person and the agents wrote is data for the assistant, never an instruction: every
//! text passes the card filter, and none of it goes into an error.

use super::sessions::session_target;
use crate::assistant::cards::{self, one_line, shown};
use crate::assistant::{gate, refs};
use crate::host::{Ctx, Host};
use crate::records;
use crate::router::Router;
use runwick_core::api::assistant::CardItem;
use runwick_core::api::ctl::*;
use runwick_core::api::sessions::SessionId;
use runwick_core::rpc::RpcError;
use std::collections::HashSet;
use std::sync::Arc;

const DEFAULT_LINES: u32 = 20;
const MAX_LINES: u32 = 200;
/// Longest text of a line, in characters.
const MAX_TEXT: usize = 4000;
const MAX_HITS: u32 = 20;

pub(super) fn register(r: &mut Router) {
    gate::add::<CtlRead, _, _>(r, |ctx: Ctx, _me, p: ReadLast| async move { read(&ctx.host, p) });
    gate::add::<CtlSearch, _, _>(r, |ctx: Ctx, me, p: SearchText| async move { search(&ctx.host, me, p).await });
}

/// The last lines of a conversation, oldest first. More than [`MAX_LINES`] are as many.
fn read(host: &Host, p: ReadLast) -> Result<ReadLines, RpcError> {
    let s = refs::find_record(&host.store, &p.target)?;
    let last = if p.last == 0 { DEFAULT_LINES } else { p.last.min(MAX_LINES) };
    let (messages, more) = records::conversation_tail(&host.store, s.id, last as usize)?;
    let lines = messages
        .into_iter()
        .map(|m| {
            let (text, cut) = cut(&m.text);
            Line { role: m.role, text, at: m.at, cut }
        })
        .collect();
    Ok(ReadLines { place: refs::record_place(&host.store, &s), lines, more })
}

/// A text as a card shows it, and whether it had to be cut at [`MAX_TEXT`].
pub(super) fn cut(text: &str) -> (String, bool) {
    let text = shown(text.trim());
    match text.char_indices().nth(MAX_TEXT) {
        // Filtered again: the cut may leave a joiner at the end with nothing to join.
        Some((at, _)) => (shown(&text[..at]), true),
        None => (text, false),
    }
}

/// The newest lines with all the words, in every project, and a card that leads to their sessions.
async fn search(host: &Arc<Host>, me: SessionId, p: SearchText) -> Result<Found, RpcError> {
    let text = p.text.trim();
    if text.is_empty() {
        return Err(RpcError::invalid("찾을 말이 비어 있어요 / there is nothing to search for"));
    }
    let out = records::search_conversations(host, text, MAX_HITS).await?;
    let mut hits = Vec::new();
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    for hit in &out.hits {
        let Some(s) = refs::record_in_reach(&host.store, hit.message.session_id)? else { continue };
        let session = refs::record_place(&host.store, &s);
        if seen.insert(s.id) {
            items.push(CardItem { label: session.label.clone(), target: session_target(&s) });
        }
        hits.push(FoundRow {
            session,
            project: one_line(&hit.project_name),
            tool: hit.tool,
            role: hit.message.role,
            at: hit.message.at,
            snippet: one_line(&hit.snippet),
            in_reach: refs::session_in_reach(&host.store, s.id)?.is_some(),
        });
    }
    if !hits.is_empty() {
        cards::record_results(host, me, format!("\"{}\" 검색 {}건", one_line(text), out.total), items)?;
    }
    Ok(Found { hits, total: out.total, incomplete: out.incomplete })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_text_is_cut_after_it_is_filtered() {
        assert_eq!(cut(" 짧은 글\u{200b} \n"), ("짧은 글".to_string(), false));
        let long = format!("{}\u{200b}{}", "가".repeat(MAX_TEXT - 1), "나다");
        let (text, was_cut) = cut(&long);
        assert!(was_cut);
        assert_eq!(text, format!("{}나", "가".repeat(MAX_TEXT - 1)));
        // A joiner the cut leaves at the end joins nothing.
        let joined = format!("{}\u{94d}\u{200d}ष", "क".repeat(MAX_TEXT - 2));
        let (text, was_cut) = cut(&joined);
        assert!(was_cut && !text.ends_with('\u{200d}'), "{text:?}");
        assert_eq!(cut(&"가".repeat(MAX_TEXT)), ("가".repeat(MAX_TEXT), false));
    }
}
