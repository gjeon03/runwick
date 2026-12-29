//! File-name search over a per-workspace index, built lazily and rebuilt when it gets old. Every
//! file is found; those in folders `.gitignore` leaves out (`node_modules`) come after the others.
//! Building runs on the blocking pool.

use super::fuzzy::{Target, prepare_query, score};
use runwick_core::api::files::{FileHit, FindResult, compose_hangul, parent_dir};
use runwick_core::rpc::RpcError;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Files indexed at most per workspace.
const INDEX_MAX: usize = 200_000;
/// An index older than this is rebuilt on the next search.
const STALE_AFTER: Duration = Duration::from_secs(15);
const DEFAULT_LIMIT: usize = 50;
const MAX_LIMIT: usize = 200;

struct Entry {
    rel: String,
    target: Target,
    /// In a folder `.gitignore` leaves out.
    aside: bool,
}

pub struct Index {
    built: Instant,
    files: Vec<Entry>,
    truncated: bool,
}

impl Index {
    pub fn build(root: &Path) -> Index {
        // The project's own files first, so the limit cuts off the others.
        let mut files = Vec::new();
        let (mut seen, mut dirs) = (HashSet::new(), HashSet::new());
        let mut truncated = false;
        for own in [true, false] {
            let walker = ignore::WalkBuilder::new(root)
                .follow_links(false)
                .standard_filters(own)
                .hidden(false)
                .filter_entry(|e| !e.file_name().to_str().is_some_and(super::is_internal))
                .build();
            for e in walker.flatten() {
                let Some(rel) = super::paths::to_rel(root, e.path()) else {
                    continue;
                };
                if !e.file_type().is_some_and(|t| t.is_file() || t.is_symlink()) {
                    if own {
                        dirs.insert(rel);
                    }
                    continue;
                }
                if !own && seen.contains(&rel) {
                    continue;
                }
                if files.len() >= INDEX_MAX {
                    truncated = true;
                    break;
                }
                if own {
                    seen.insert(rel.clone());
                }
                let target = Target::new(&compose_hangul(&rel));
                let aside = !own && !dirs.contains(parent_dir(&rel));
                files.push(Entry { rel, target, aside });
            }
            if truncated {
                break;
            }
        }
        Index { built: Instant::now(), files, truncated }
    }

    pub fn search(&self, query: &str, limit: usize) -> FindResult {
        let q = prepare_query(query);
        let limit = if limit == 0 { DEFAULT_LIMIT } else { limit.min(MAX_LIMIT) };
        let mut hits: Vec<(bool, FileHit)> = if q.is_empty() {
            Vec::new()
        } else {
            self.files
                .iter()
                .filter_map(|e| {
                    let m = score(&q, &e.target)?;
                    Some((e.aside, FileHit { path: e.rel.clone(), matched: m.positions, score: m.score }))
                })
                .collect()
        };
        hits.sort_by(|(ai, a), (bi, b)| {
            ai.cmp(bi).then_with(|| b.score.cmp(&a.score)).then_with(|| a.path.len().cmp(&b.path.len()))
        });
        hits.truncate(limit);
        let hits = hits.into_iter().map(|(_, h)| h).collect();
        FindResult { hits, indexed: self.files.len(), truncated: self.truncated }
    }
}

type Slot = Arc<tokio::sync::Mutex<Option<Arc<Index>>>>;

fn slots() -> &'static Mutex<HashMap<PathBuf, Slot>> {
    static SLOTS: OnceLock<Mutex<HashMap<PathBuf, Slot>>> = OnceLock::new();
    SLOTS.get_or_init(Default::default)
}

/// Drop the index for a workspace so the next search sees new files.
pub fn invalidate(root: &Path) {
    if let Some(slot) = slots().lock().unwrap().get(root).cloned()
        && let Ok(mut g) = slot.try_lock()
    {
        *g = None;
    }
}

/// Search, rebuilding the index first when it is missing or stale. Concurrent searches of the
/// same workspace wait for one build instead of walking the folder twice.
pub async fn find(root: PathBuf, query: String, limit: usize) -> Result<FindResult, RpcError> {
    let slot = slots().lock().unwrap().entry(root.clone()).or_default().clone();
    let mut guard = slot.lock().await;
    let fresh = guard.as_ref().filter(|i| i.built.elapsed() < STALE_AFTER).cloned();
    let index = match fresh {
        Some(i) => i,
        None => {
            let r = root.clone();
            let built = tokio::task::spawn_blocking(move || Index::build(&r)).await.map_err(RpcError::internal)?;
            let built = Arc::new(built);
            *guard = Some(built.clone());
            built
        }
    };
    drop(guard);
    tokio::task::spawn_blocking(move || index.search(&query, limit)).await.map_err(RpcError::internal)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_everything_with_folders_git_leaves_out_last() {
        let d = tempfile::tempdir().unwrap();
        let r = std::fs::canonicalize(d.path()).unwrap();
        std::fs::create_dir_all(r.join(".git")).unwrap();
        std::fs::write(r.join(".gitignore"), "node_modules/\nsettings*.json\n").unwrap();
        std::fs::write(r.join("settings.json"), "").unwrap();
        std::fs::write(r.join(".git/settings.json"), "").unwrap();
        std::fs::create_dir_all(r.join(".claude")).unwrap();
        std::fs::write(r.join(".claude/settings.json"), "").unwrap();
        std::fs::create_dir_all(r.join("node_modules/pkg")).unwrap();
        std::fs::write(r.join("node_modules/pkg/auth.js"), "").unwrap();
        std::fs::write(r.join("node_modules/pkg/settings.json"), "").unwrap();
        std::fs::create_dir_all(r.join("src/auth")).unwrap();
        std::fs::write(r.join("src/auth/session.ts"), "").unwrap();
        std::fs::write(r.join("src/auth.ts"), "").unwrap();
        std::fs::create_dir_all(r.join("docs")).unwrap();
        std::fs::write(r.join("docs/회의 메모.md"), "").unwrap();
        let idx = Index::build(&r);
        let res = idx.search("auth", 10);
        assert_eq!(res.hits[0].path, "src/auth.ts");
        assert_eq!(res.hits.last().unwrap().path, "node_modules/pkg/auth.js");
        let settings: Vec<String> = idx.search("settings.json", 10).hits.into_iter().map(|h| h.path).collect();
        assert_eq!(settings, ["settings.json", ".claude/settings.json", "node_modules/pkg/settings.json"]);
        assert_eq!(idx.search("ㅎㅇ", 10).hits[0].path, "docs/회의 메모.md");
        assert!(idx.search("", 10).hits.is_empty());
        assert_eq!(res.indexed, 8);
    }

    #[tokio::test]
    async fn find_sees_new_files_after_invalidate() {
        let d = tempfile::tempdir().unwrap();
        let r = std::fs::canonicalize(d.path()).unwrap();
        std::fs::write(r.join("one.md"), "").unwrap();
        assert_eq!(find(r.clone(), "one".into(), 5).await.unwrap().hits.len(), 1);
        std::fs::write(r.join("two.md"), "").unwrap();
        invalidate(&r);
        assert_eq!(find(r.clone(), "two".into(), 5).await.unwrap().hits.len(), 1);
    }

    /// By hand: `RUNWICK_FIND_DIR=<project> cargo test --release find_speed -- --ignored --nocapture`.
    #[test]
    #[ignore = "measures a real folder"]
    fn find_speed() {
        let r = std::fs::canonicalize(std::env::var("RUNWICK_FIND_DIR").unwrap()).unwrap();
        let t = Instant::now();
        let idx = Index::build(&r);
        let built = t.elapsed();
        let t = Instant::now();
        let first = idx.search("settings", 60).hits.into_iter().next().map(|h| h.path);
        println!("{} files, build {built:?}, search {:?}, first {first:?}", idx.files.len(), t.elapsed());
    }
}
