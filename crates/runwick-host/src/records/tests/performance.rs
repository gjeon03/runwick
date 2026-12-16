//! Opt-in Korean search workload. The per-query timing includes normal host dispatch and
//! wire encoding, and the writer shares the same store lock as production record collection.
use super::*;
use runwick_core::rpc::{Message as RpcMessage, Method, ResBody};
use runwick_core::wire::Frame;
use rusqlite::{Connection, params};
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

const TERMS: [(&str, usize); 5] = [("권한", 1000), ("만료", 10_000), ("승인", 50_000), ("권한값", 1000), ("부재", 0)];

fn seed(path: &Path) -> (SessionId, SessionId) {
    let d = data_in(Store::open(path).unwrap());
    let sessions: Vec<_> = (1..=20).map(Uuid::from_u128).collect();
    let mut random: u32 = 0x46b7_902d;
    d.store.tx(|c| {
        c.execute("DELETE FROM messages", [])?;
        for id in &sessions {
            c.execute(
                "INSERT INTO sessions(id, project_id, workspace_id, title, tool, cwd, created_at)
                 SELECT ?1, project_id, workspace_id, '검색 시험', 'claude', cwd, created_at
                 FROM sessions WHERE id=?2",
                params![id, d.session],
            )?;
        }
        let mut insert = c.prepare(
            "INSERT INTO messages(id, session_id, project_id, workspace_id, provider_msg_id, seq, role, text, at, collected_at)
             SELECT ?1, id, project_id, workspace_id, ?2, ?3, 'assistant', ?4, ?5, ?5 FROM sessions WHERE id=?6",
        )?;
        let template = "변경 요청에 따른 실행 기록과 버전별 설정을 확인했습니다. 작업 공간의 설정 파일과 비교한 결과를 남깁니다. ";
        let prefix = template.repeat(3);
        for n in 0..100_000usize {
            let session = n % sessions.len();
            let seq = n / sessions.len();
            let bucket = (seq * 37 + session + 13) % 100;
            random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let permission = if bucket == 0 { "권한값" } else { "" };
            let expiration = if bucket < 10 { "만료" } else { "" };
            let approval = if bucket < 50 { "승인" } else { "" };
            let body = format!("{prefix} request-{random:08x} {permission} {expiration} {approval} {template}");
            let at = chrono::DateTime::from_timestamp(1_760_000_000 + n as i64, 0).unwrap();
            insert.execute(params![
                Uuid::from_u128(n as u128 + 100),
                n.to_string(),
                seq as i64,
                body,
                crate::store::ts_to_sql(&at),
                sessions[session],
            ])?;
        }
        Ok(())
    }).unwrap();
    (sessions[0], d.codex)
}

fn percentile(times: &mut [Duration], percent: usize) -> f64 {
    times.sort_unstable();
    times[(times.len() * percent).div_ceil(100) - 1].as_secs_f64() * 1000.
}

struct Capture {
    stop: Arc<AtomicBool>,
    threads: Vec<thread::JoinHandle<()>>,
}

impl Capture {
    fn start(host: Arc<Host>, session: SessionId, dir: &Path, method: &'static str) -> Self {
        let path = dir.join("stream.jsonl");
        let mut file = File::create(&path).unwrap();
        let mut reader = BufReader::new(File::open(path).unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let quit = stop.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let writer = thread::spawn(move || {
            let start = Instant::now();
            for n in 0u32.. {
                if quit.load(Ordering::Relaxed) {
                    break;
                }
                writeln!(file, r#"{{"type":"user","timestamp":"2026-12-01T00:00:00Z","uuid":"bench-{n}","message":{{"content":"captureprobe{n}"}}}}"#).unwrap();
                tx.send(Instant::now()).unwrap();
                thread::sleep((start + Duration::from_millis(100) * (n + 1)).saturating_duration_since(Instant::now()));
            }
        });
        let db_path = dir.join("runwick.db");
        let capture = thread::spawn(move || {
            let probe = Connection::open_with_flags(db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
            let row = host.store.with(|c| db::session_row(c, session)).unwrap().unwrap();
            let mut src = db::Source::new(CaptureState::Collecting);
            let mut latencies = Vec::new();
            let mut commits = Vec::new();
            let mut collected = 0;
            let start = Instant::now();
            loop {
                thread::sleep(Duration::from_secs(2));
                let mut written = Vec::new();
                let ended = loop {
                    match rx.try_recv() {
                        Ok(w) => written.push(w),
                        Err(std::sync::mpsc::TryRecvError::Empty) => break false,
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => break true,
                    }
                };
                if !written.is_empty() {
                    let mut items = Vec::new();
                    for _ in &written {
                        let mut line = String::new();
                        src.offset += reader.read_line(&mut line).unwrap() as u64;
                        items.extend(parse::claude_line(&line));
                    }
                    let now = runwick_core::now();
                    let requested = Instant::now();
                    let added = host
                        .store
                        .tx(|c| {
                            let added = db::store_items(c, &row, &mut src, &items, &now)?;
                            db::save_source(c, session, &src)?;
                            Ok(added)
                        })
                        .unwrap();
                    commits.push(requested.elapsed());
                    assert_eq!(added, written.len());
                    collected += added;
                    assert_eq!(
                        probe
                            .query_row(
                                "SELECT COUNT(*) FROM messages_fts WHERE messages_fts MATCH 'captureprobe'",
                                [],
                                |r| r.get::<_, i64>(0)
                            )
                            .unwrap(),
                        collected as i64
                    );
                    let visible = Instant::now();
                    latencies.extend(written.into_iter().map(|w| visible.duration_since(w)));
                }
                if ended {
                    break;
                }
            }
            println!(
                "CAPTURE {method} rows={collected} seconds={:.2} batches={} source_visible_p95_ms={:.2} request_commit_p95_ms={:.2}",
                start.elapsed().as_secs_f64(),
                commits.len(),
                percentile(&mut latencies, 95),
                percentile(&mut commits, 95)
            );
        });
        Self { stop, threads: vec![writer, capture] }
    }
    fn finish(self) {
        self.stop.store(true, Ordering::Relaxed);
        for thread in self.threads {
            thread.join().unwrap();
        }
    }
}

async fn request(
    router: &Router,
    ctx: &Ctx,
    method: &str,
    q: &serde_json::Value,
    expected: usize,
) -> (Duration, usize) {
    let start = Instant::now();
    let value = router.dispatch(ctx.clone(), method, q.clone()).await.unwrap();
    assert_eq!(value["hits"].as_array().unwrap().len(), expected.min(50));
    if method == RecordsSearch::NAME {
        assert_eq!(value["total"].as_u64(), Some(expected as u64));
    }
    let bytes = Frame::Message(RpcMessage::Res { id: 1, body: ResBody::Ok(value) }).encode().unwrap().len();
    (start.elapsed(), bytes)
}

#[tokio::test]
#[ignore = "100k file-backed records and real-time 10 messages/s ingestion; run with --ignored --nocapture"]
async fn benchmark_korean_search() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().join("base.db");
    let (session, writer) = seed(&base);
    println!("SEED bytes={} messages=100000", std::fs::metadata(&base).unwrap().len());
    let mut router = Router::default();
    register(&mut router);
    for method in [RecordsSearch::NAME, RecordsSearchPage::NAME] {
        for concurrent in [false, true] {
            let dir = tempfile::tempdir_in(tmp.path()).unwrap();
            let db = dir.path().join("runwick.db");
            std::fs::copy(&base, &db).unwrap();
            let (h, _events) = test_host(Store::open(&db).unwrap());
            let ctx = Ctx { host: h.clone(), client: h.bus.get(1).unwrap() };
            ctx.client.interactive.store(true, Ordering::Relaxed);
            let collector = concurrent.then(|| Capture::start(h.clone(), writer, dir.path(), method));
            let mut conditions = Vec::new();
            for (term, all) in TERMS {
                for (name, scope, expected) in
                    [("all", Scope::All, all), ("session", Scope::Session { id: session }, all / 20)]
                {
                    let search = SearchQuery { text: term.into(), scope, ..Default::default() };
                    let params = if method == RecordsSearch::NAME {
                        serde_json::to_value(search)
                    } else {
                        serde_json::to_value(PageQuery { search, after: None })
                    }
                    .unwrap();
                    let (first, _) = request(&router, &ctx, method, &params, expected).await;
                    conditions.push((term, name, params, expected, first, Vec::new(), 0));
                }
            }
            let start = Instant::now();
            // Keep continuous search traffic until the poller has received at least twenty
            // full batches, even if the first thirty measured rounds completed sooner.
            let mut round = 0;
            while round < 30 || concurrent && start.elapsed() < Duration::from_secs(42) {
                for (_, _, params, expected, _, times, bytes) in &mut conditions {
                    let (time, size) = request(&router, &ctx, method, params, *expected).await;
                    if round < 30 {
                        times.push(time);
                        *bytes = size;
                    }
                }
                round += 1;
            }
            for (term, scope, _, _, first, mut times, bytes) in conditions {
                println!(
                    "SEARCH {method} {concurrent} {term} {scope} first={:.2} p50={:.2} p95={:.2} bytes={bytes}",
                    first.as_secs_f64() * 1000.,
                    percentile(&mut times, 50),
                    percentile(&mut times, 95)
                );
            }
            if let Some(c) = collector {
                c.finish();
            }
        }
    }
}
