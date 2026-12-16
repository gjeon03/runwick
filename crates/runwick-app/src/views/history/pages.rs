//! The open search and its per-host cursors. Only that search owns its results, so a late
//! answer from an old query cannot replace the visible list.
use super::DateRange;
use crate::App;
use crate::client::{EVENT_CONN_LOST, EVENT_CONN_READY, HostKey};
use runwick_core::Ts;
use runwick_core::api::records::*;
use runwick_core::api::sessions::Tool;
use runwick_core::rpc::{EVENT_CHANGED, RpcError, codes, topic};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use uuid::Uuid;

pub(super) const PAGE: u32 = 50;

#[derive(Clone, PartialEq)]
pub(super) struct Selection {
    pub text: String,
    pub scope: Scope,
    pub host: Option<HostKey>,
    pub date: DateRange,
    pub tool: Option<Tool>,
}

#[derive(Default)]
pub(super) struct Browser {
    selection: Option<Selection>,
    query: SearchQuery,
    pub hosts: BTreeMap<HostKey, Results>,
    // One explicit click can span several rounds when every new page contains only copies.
    more_click: Option<MoreClick>,
}

struct MoreClick {
    hosts: Vec<HostKey>,
    filter: Option<HostKey>,
    unique_before: usize,
}

#[derive(Default)]
pub(super) struct Results {
    pub hits: Vec<Arc<SearchRow>>,
    pub next: Option<SearchCursor>,
    pub pending: Option<Uuid>,
    pub loaded: bool,
    pub dirty: bool,
    pub expanded: bool,
    pub error: Option<String>,
    pub legacy_total: Option<u64>,
    pub collecting: u32,
    pub incomplete: u32,
    pub scanned: bool,
    pub index_error: Option<String>,
}

impl Results {
    pub fn needs_first(&self) -> bool {
        self.pending.is_none() && self.error.is_none() && (!self.loaded || (self.dirty && !self.expanded))
    }
    pub fn more(&self) -> bool {
        self.next.is_some() || self.legacy_total.is_some_and(|n| self.hits.len() < 500 && (self.hits.len() as u64) < n)
    }
    fn receive(&mut self, page: SearchPage, more: bool) {
        if page.stale {
            // A restore or removal of the largest row id invalidated the next cursor.
            // Keep the user's reading position until they choose to start a new search.
            self.pending = None;
            self.next = None;
            self.dirty = true;
            self.expanded = true;
            return;
        }
        if more
            && let (Some(prev), Some(next)) = (&self.next, &page.next)
            && (page.hits.is_empty()
                || prev.generation != next.generation
                || prev.max_rid != next.max_rid
                || (next.last_at.as_str(), next.last_rid) >= (prev.last_at.as_str(), prev.last_rid))
        {
            self.pending = None;
            self.next = None;
            self.error = Some("실행 관리자에서 다음 검색 위치를 받지 못했어요.".into());
            return;
        }
        if !more {
            self.hits.clear();
        }
        self.hits.extend(page.hits.into_iter().map(Arc::new));
        self.next = page.next;
        self.collecting = page.collecting;
        self.incomplete = page.incomplete;
        self.index_error = page.index_error;
        self.scanned = page.scanned;
        self.loaded = true;
        self.pending = None;
    }
    pub fn capped(&self) -> bool {
        self.legacy_total.is_some_and(|n| n > 500 && self.hits.len() >= 500)
    }
}

impl Browser {
    pub fn preferred(&self, id: MessageId, connected: &[HostKey]) -> Option<(HostKey, bool)> {
        connected
            .iter()
            .filter_map(|host| {
                let row = self.hosts.get(host)?.hits.iter().find(|r| r.id == id)?;
                Some((*host, row.original))
            })
            .min_by_key(|(host, original)| (!*original, *host))
    }

    /// Decide whether the displayed search needs another round for the same click. Wait
    /// for all visible devices so a quick duplicate page cannot outrun a slower unique hit.
    pub fn next_round(
        &mut self,
        clicked: bool,
        hosts: &[HostKey],
        filter: Option<HostKey>,
        unique_count: usize,
    ) -> Vec<HostKey> {
        if clicked {
            self.more_click = Some(MoreClick { hosts: hosts.to_vec(), filter, unique_before: unique_count });
        }
        let Some(click) = &self.more_click else { return Vec::new() };
        if click.hosts != hosts || click.filter != filter {
            self.more_click = None;
            return Vec::new();
        }
        let mut next = Vec::new();
        let mut failed = false;
        for host in hosts.iter().filter(|h| filter.is_none_or(|f| f == **h)) {
            let Some(r) = self.hosts.get(host) else {
                self.more_click = None;
                return Vec::new();
            };
            if r.pending.is_some() {
                return Vec::new();
            }
            failed |= r.error.is_some();
            if r.more() && r.error.is_none() {
                next.push(*host);
            }
        }
        if failed || next.is_empty() || click.unique_before != unique_count {
            self.more_click = None;
            if !clicked {
                return Vec::new();
            }
        }
        next
    }

    pub fn reset(&mut self) {
        self.more_click = None;
        self.selection = None;
        self.hosts.clear();
    }

    pub fn select(&mut self, s: Selection, now: Ts) {
        if self.selection.as_ref() == Some(&s)
            && (s.date != DateRange::Today || self.query.from == super::search::from_time(s.date, now))
        {
            return;
        }
        self.more_click = None;
        self.hosts.clear();
        self.query = SearchQuery {
            text: s.text.clone(),
            scope: s.scope,
            from: super::search::from_time(s.date, now),
            tool: s.tool,
            limit: PAGE,
            ..Default::default()
        };
        self.selection = Some(s);
    }
}

pub(crate) fn on_event(app: &mut App, host: HostKey, event: &str, data: &serde_json::Value) {
    let browser = &mut app.feat.history.browser;
    if matches!(event, EVENT_CONN_LOST | EVENT_CONN_READY) {
        browser.more_click = None;
        browser.hosts.remove(&host);
    } else if event == EVENT_CHANGED
        && data.get("topics").and_then(|t| t.as_array()).is_some_and(|topics| {
            topics.iter().any(|v| matches!(v.as_str(), Some(topic::MESSAGES | topic::PINS | topic::SESSIONS)))
        })
        && let Some(r) = browser.hosts.get_mut(&host)
    {
        r.dirty = true;
    }
}

pub(super) fn load(app: &mut App, host: HostKey, more: bool) {
    let browser = &mut app.feat.history.browser;
    let r = browser.hosts.entry(host).or_default();
    if r.pending.is_some() || (more && !r.more()) {
        return;
    }
    let id = Uuid::new_v4();
    r.pending = Some(id);
    r.error = None;
    if more {
        r.expanded = true;
    } else {
        r.dirty = false;
    }
    let search = browser.query.clone();
    if r.legacy_total.is_some() {
        let limit = if more { r.hits.len() as u32 + PAGE } else { PAGE };
        legacy(app, host, id, search, limit);
        return;
    }
    let after = if more { r.next.clone() } else { None };
    app.hub.call::<RecordsSearchPage>(host, PageQuery { search: search.clone(), after }, move |app, res| {
        let Some(r) = active(app, host, id) else { return };
        match res {
            Ok(page) => r.receive(page, more),
            Err(e) if e.code == codes::UNKNOWN_METHOD => legacy(app, host, id, search, PAGE),
            Err(e) => failed(r, e),
        }
    });
}

fn active(app: &mut App, host: HostKey, id: Uuid) -> Option<&mut Results> {
    app.feat.history.browser.hosts.get_mut(&host).filter(|r| r.pending == Some(id))
}

fn failed(r: &mut Results, e: RpcError) {
    r.error = Some(e.message);
    r.pending = None;
}

fn legacy(app: &App, host: HostKey, id: Uuid, mut search: SearchQuery, limit: u32) {
    search.limit = limit.min(500);
    app.hub.call::<RecordsSearch>(host, search, move |app, res| {
        let Some(r) = active(app, host, id) else { return };
        match res {
            Ok(old) => {
                r.next = None;
                if limit > PAGE && old.hits.len() <= r.hits.len() && (old.hits.len() as u64) < old.total {
                    r.pending = None;
                    r.legacy_total = None;
                    r.error = Some("실행 관리자에서 다음 검색 결과를 받지 못했어요.".into());
                    return;
                }
                r.hits = old.hits.into_iter().map(|hit| Arc::new(hit.into())).collect();
                r.collecting = old.collecting;
                r.incomplete = old.incomplete;
                r.scanned = old.scanned;
                r.index_error = old.index_error;
                r.legacy_total = Some(old.total);
                r.loaded = true;
                r.pending = None;
            }
            Err(e) => failed(r, e),
        }
    });
}

/// A synced copy has the same message id as the original. Prefer the host that can
/// actually continue the conversation; otherwise prefer the local readable copy.
pub(super) fn unique<'a>(results: impl Iterator<Item = (HostKey, &'a Results)>) -> Vec<(HostKey, Arc<SearchRow>)> {
    let mut rows = HashMap::new();
    for (host, result) in results {
        for hit in &result.hits {
            let current = rows.entry(hit.id).or_insert((host, hit));
            if (!hit.original, host) < (!current.1.original, current.0) {
                *current = (host, hit);
            }
        }
    }
    let mut rows: Vec<_> = rows.into_values().map(|(h, r)| (h, r.clone())).collect();
    rows.sort_unstable_by_key(|(_, r)| std::cmp::Reverse((r.at, r.id)));
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selection(date: DateRange) -> Selection {
        Selection { text: "만료".into(), scope: Scope::All, host: None, date, tool: None }
    }

    fn row(n: u128, original: bool) -> SearchRow {
        SearchRow {
            id: Uuid::from_u128(n),
            project_id: Uuid::nil(),
            session_id: Uuid::nil(),
            at: "2026-12-07T03:00:00Z".parse().unwrap(),
            role: Role::Assistant,
            sidechain: false,
            session_title: "검증".into(),
            project_name: "작업".into(),
            tool: Tool::Codex,
            snippet: "만료".into(),
            highlights: Vec::new(),
            pinned: false,
            original,
        }
    }

    #[test]
    fn stationary_search_reuses_one_request_until_a_relevant_change() {
        for date in [DateRange::Week, DateRange::Month] {
            let mut app = App::offline(&egui::Context::default());
            let start: Ts = "2026-12-15T05:00:00Z".parse().unwrap();
            let host = HostKey::Local;
            let mut count = 0;
            for tick in 0..120 {
                if tick == 60 {
                    on_event(&mut app, host, EVENT_CHANGED, &serde_json::json!({"topics":[topic::MESSAGES]}));
                }
                let browser = &mut app.feat.history.browser;
                browser.select(selection(date), start + chrono::Duration::milliseconds(tick * 100));
                assert_eq!(browser.query.from, super::super::search::from_time(date, start));
                if browser.hosts.entry(host).or_default().needs_first() {
                    load(&mut app, host, false);
                    count += 1;
                    let r = app.feat.history.browser.hosts.get_mut(&host).unwrap();
                    assert!(!r.needs_first());
                    r.receive(SearchPage::default(), false);
                }
            }
            assert_eq!(count, 2);
            let browser = &mut app.feat.history.browser;
            let late = Uuid::new_v4();
            browser.hosts.get_mut(&host).unwrap().pending = Some(late);
            browser.select(Selection { text: "다른 검색".into(), ..selection(date) }, start);
            assert!(active(&mut app, host, late).is_none());
        }
    }

    #[test]
    fn today_changes_once_at_local_midnight() {
        use chrono::TimeZone;
        let start = chrono::Local.with_ymd_and_hms(2026, 12, 14, 23, 59, 59).earliest().unwrap().to_utc();
        let mut browser = Browser::default();
        browser.select(selection(DateRange::Today), start);
        let before = browser.query.from;
        browser.hosts.entry(HostKey::Local).or_default();
        browser.select(selection(DateRange::Today), start + chrono::Duration::milliseconds(100));
        assert_eq!(browser.hosts.len(), 1);
        browser.select(selection(DateRange::Today), start + chrono::Duration::seconds(1));
        assert_ne!(browser.query.from, before);
        assert!(browser.hosts.is_empty());
    }

    #[test]
    fn two_hosts_keep_120_distinct_message_ids_and_recover_the_record_route() {
        let mut app = App::offline(&egui::Context::default());
        let a = HostKey::Local;
        let b = HostKey::Device(Uuid::new_v4());
        let remote = |range: std::ops::Range<u128>| SearchPage {
            hits: range.map(|i| row(i, true)).collect(),
            ..Default::default()
        };
        let browser = &mut app.feat.history.browser;
        browser
            .hosts
            .entry(a)
            .or_default()
            .receive(SearchPage { hits: (0..100).map(|i| row(i, i < 20)).collect(), ..Default::default() }, false);
        let result = browser.hosts.entry(b).or_default();
        result.receive(remote(20..70), false);
        assert_eq!(unique(browser.hosts.iter().map(|(h, r)| (*h, r))).len(), 100);
        browser.hosts.get_mut(&b).unwrap().receive(remote(70..120), true);
        let rows = unique(browser.hosts.iter().map(|(h, r)| (*h, r)));
        assert_eq!(rows.len(), 120);
        assert!(rows.windows(2).all(|p| p[0].1.id > p[1].1.id));
        assert_eq!(browser.preferred(Uuid::from_u128(50), &[a, b]), Some((b, true)));
        let r = browser.hosts.get_mut(&b).unwrap();
        r.expanded = true;
        on_event(&mut app, b, EVENT_CHANGED, &serde_json::json!({"topics":[topic::PINS]}));
        let r = &app.feat.history.browser.hosts[&b];
        assert!(r.dirty && !r.needs_first(), "keep the visible pages until refreshed");
        on_event(&mut app, b, EVENT_CONN_LOST, &serde_json::Value::Null);
        let browser = &mut app.feat.history.browser;
        assert_eq!(unique(browser.hosts.iter().map(|(h, r)| (*h, r))).len(), 100);
        assert_eq!(browser.preferred(Uuid::from_u128(50), &[a]), Some((a, false)));
        browser.hosts.entry(b).or_default().receive(remote(20..120), false);
        assert_eq!(unique(browser.hosts.iter().map(|(h, r)| (*h, r))).len(), 120);
    }

    fn page(ids: &[u128], position: Option<i64>) -> SearchPage {
        SearchPage {
            hits: ids.iter().map(|&id| row(id, true)).collect(),
            next: position.map(|last_rid| SearchCursor {
                generation: Uuid::nil(),
                max_rid: 1000,
                last_at: "2026-12-07T03:00:00Z".into(),
                last_rid,
            }),
            ..Default::default()
        }
    }

    #[test]
    fn one_click_waits_for_both_hosts_and_reads_through_copy_only_pages() {
        let a = HostKey::Local;
        let b = HostKey::Device(Uuid::new_v4());
        let hosts = [a, b];
        let mut browser = Browser::default();
        browser.hosts.entry(a).or_default().receive(page(&[1, 2], Some(100)), false);
        browser.hosts.entry(b).or_default().receive(page(&[3, 4], Some(100)), false);
        let count = |browser: &Browser| unique(browser.hosts.iter().map(|(k, r)| (*k, r))).len();

        assert_eq!(browser.next_round(true, &hosts, None, count(&browser)), hosts);
        browser.hosts.get_mut(&b).unwrap().pending = Some(Uuid::new_v4());
        browser.hosts.get_mut(&a).unwrap().receive(page(&[4], Some(80)), true);
        assert!(browser.next_round(false, &hosts, None, count(&browser)).is_empty());
        browser.hosts.get_mut(&b).unwrap().receive(page(&[2], Some(80)), true);
        assert_eq!(browser.next_round(false, &hosts, None, count(&browser)), hosts);

        browser.hosts.get_mut(&a).unwrap().receive(page(&[3], None), true);
        browser.hosts.get_mut(&b).unwrap().receive(page(&[1], Some(60)), true);
        assert_eq!(browser.next_round(false, &hosts, None, count(&browser)), [b]);
        browser.hosts.get_mut(&b).unwrap().receive(page(&[5], Some(40)), true);
        assert!(browser.next_round(false, &hosts, None, count(&browser)).is_empty());
        assert!(browser.more_click.is_none());
        assert_eq!(count(&browser), 5);

        assert_eq!(browser.next_round(true, &hosts, None, 5), [b]);
        browser.hosts.get_mut(&b).unwrap().receive(page(&[3], None), true);
        assert!(browser.next_round(false, &hosts, None, 5).is_empty());
        assert!(browser.more_click.is_none(), "stop after a final page containing only copies");
    }

    #[test]
    fn changing_the_filter_connection_or_search_cancels_loading_more() {
        let mut app = App::offline(&egui::Context::default());
        let hosts = [HostKey::Local, HostKey::Device(Uuid::new_v4())];
        for h in hosts {
            app.feat.history.browser.hosts.entry(h).or_default().receive(page(&[1], Some(50)), false);
        }
        let browser = &mut app.feat.history.browser;
        assert_eq!(browser.next_round(true, &hosts, None, 1), hosts);
        assert!(browser.next_round(false, &hosts, Some(hosts[0]), 1).is_empty());
        assert!(browser.next_round(false, &hosts, None, 1).is_empty());
        assert_eq!(browser.next_round(true, &hosts, None, 1), hosts);
        on_event(&mut app, hosts[1], EVENT_CONN_LOST, &serde_json::Value::Null);
        let browser = &mut app.feat.history.browser;
        assert!(browser.next_round(false, &hosts[..1], None, 1).is_empty());
        assert_eq!(browser.next_round(true, &hosts[..1], None, 1), [hosts[0]]);
        browser.select(selection(DateRange::Month), runwick_core::now());
        assert!(browser.more_click.is_none());
    }

    #[test]
    fn one_failed_host_or_a_stalled_cursor_stops_automatic_paging() {
        let hosts = [HostKey::Local, HostKey::Device(Uuid::new_v4())];
        let mut browser = Browser::default();
        for h in hosts {
            browser.hosts.entry(h).or_default().receive(page(&[1], Some(50)), false);
        }
        assert_eq!(browser.next_round(true, &hosts, None, 1), hosts);
        browser.hosts.get_mut(&hosts[0]).unwrap().receive(page(&[1], Some(50)), true);
        browser.hosts.get_mut(&hosts[1]).unwrap().receive(page(&[1], Some(40)), true);
        assert!(browser.next_round(false, &hosts, None, 1).is_empty());
        assert!(browser.hosts[&hosts[0]].error.is_some());
        assert!(browser.more_click.is_none());
        // An explicit new click can still ask the healthy device for its next page.
        assert_eq!(browser.next_round(true, &hosts, None, 1), [hosts[1]]);
        assert!(browser.next_round(false, &hosts, None, 1).is_empty());
    }

    #[test]
    fn an_expired_cursor_keeps_visible_results_until_the_person_refreshes() {
        let mut r = Results::default();
        r.receive(SearchPage { hits: vec![row(1, true)], ..Default::default() }, false);
        r.receive(SearchPage { stale: true, ..Default::default() }, true);
        assert_eq!(r.hits[0].id, Uuid::from_u128(1));
        assert!(r.dirty && r.expanded && !r.more() && !r.needs_first());
    }

    #[test]
    fn older_host_stops_at_500_and_reports_its_limit() {
        let mut r = Results { legacy_total: Some(501), ..Default::default() };
        r.hits = (0..450).map(|i| Arc::new(row(i, false))).collect();
        assert!(r.more());
        r.hits.extend((450..500).map(|i| Arc::new(row(i, false))));
        assert!(r.capped() && !r.more());
    }
}
