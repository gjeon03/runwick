//! Conversations the CLIs saved on this computer, read from the start (and, for Claude Code's
//! title, the end) of their transcripts. Files can be over a gigabyte: they are never read whole.

use crate::records::locate::{Roots, claude_dir_name, claude_transcript, codex_transcript};
use crate::records::parse::{self, Item};
use runwick_core::Ts;
use runwick_core::api::records::Role;
use runwick_core::api::sessions::Tool;
use serde_json::Value;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use uuid::Uuid;

/// Most conversations of one tool offered at once, newest first.
const MAX_FOUND: usize = 200;
/// How far into a file the first message of the person is looked for (pictures are part of it).
const HEAD: u64 = 32 * 1024 * 1024;
/// How much of the end is searched for Claude Code's title, which it writes again and again.
const TAIL: u64 = 256 * 1024;
/// Claude Code shortens longer folder names.
const CLAUDE_DIR_MAX: usize = 200;
const TITLE_CHARS: usize = 80;

#[derive(Debug, Clone, PartialEq)]
pub struct Conversation {
    pub tool: Tool,
    pub id: String,
    pub title: String,
    /// Where it was started: its CLI finds it again only from there.
    pub cwd: String,
    pub last_active_at: Ts,
}

/// Conversations started in a folder `inside` accepts, newest first. `folder` narrows the search
/// for Claude Code, whose folders are named after the working directory.
pub fn list(roots: &Roots, folder: &Path, inside: impl Fn(&Path) -> bool) -> Vec<Conversation> {
    let mut found = newest(claude_files(&roots.claude, folder), |p, at| claude(p, at, &inside));
    let names = codex_names(roots);
    found.extend(newest(codex_files(&roots.codex), |p, at| codex(p, at, &names, &inside)));
    found.sort_by_key(|c| std::cmp::Reverse(c.last_active_at));
    found
}

/// The conversation `id`, wherever it was started.
pub fn one(roots: &Roots, tool: Tool, id: &str) -> Option<Conversation> {
    // The id becomes part of a path and of a command line.
    Uuid::parse_str(id).ok()?;
    let anywhere = |_: &Path| true;
    match tool {
        Tool::Claude => {
            let path = claude_transcript(&roots.claude, "", id, true)?;
            claude(&path, modified(&path)?, &anywhere)
        }
        Tool::Codex => {
            let path = codex_transcript(&roots.codex, id, chrono::Local::now(), true)?;
            codex(&path, modified(&path)?, &codex_names(roots), &anywhere)
        }
        Tool::Shell => None,
    }
}

fn newest(
    mut files: Vec<(SystemTime, PathBuf)>,
    read: impl Fn(&Path, SystemTime) -> Option<Conversation>,
) -> Vec<Conversation> {
    files.sort_by(|a, b| b.cmp(a));
    files.iter().filter_map(|(at, path)| read(path, *at)).take(MAX_FOUND).collect()
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).ok()?.modified().ok()
}

fn entries(dir: &Path) -> impl Iterator<Item = PathBuf> {
    std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path())
}

fn transcripts(dir: &Path) -> impl Iterator<Item = (SystemTime, PathBuf)> {
    entries(dir).filter(|p| p.extension().is_some_and(|e| e == "jsonl")).filter_map(|p| Some((modified(&p)?, p)))
}

fn claude_files(root: &Path, folder: &Path) -> Vec<(SystemTime, PathBuf)> {
    let folder = folder.to_string_lossy();
    // Claude Code composes the letters of other scripts, the disk may keep them apart (Korean on
    // macOS): compare up to there, a letter that may carry an accent left out. The folder in the
    // transcript decides.
    let plain = folder.find(|ch: char| !ch.is_ascii()).map_or(folder.len(), |at| at.saturating_sub(1));
    let mut name = claude_dir_name(&folder[..plain]);
    name.truncate(CLAUDE_DIR_MAX);
    entries(root)
        .filter(|d| d.file_name().is_some_and(|n| n.to_string_lossy().starts_with(&name)))
        .flat_map(|d| transcripts(&d).collect::<Vec<_>>())
        .collect()
}

fn codex_files(root: &Path) -> Vec<(SystemTime, PathBuf)> {
    let below = |dirs: Vec<PathBuf>| dirs.iter().flat_map(|d| entries(d).collect::<Vec<_>>()).collect::<Vec<_>>();
    let days = below(below(entries(root).collect()));
    days.iter().flat_map(|d| transcripts(d).collect::<Vec<_>>()).collect()
}

/// Complete lines from the first [`HEAD`] bytes (a line cut off there is not JSON any more).
fn head(path: &Path) -> Option<impl Iterator<Item = String>> {
    let file = std::fs::File::open(path).ok()?;
    let mut reader = BufReader::new(file.take(HEAD));
    Some(std::iter::from_fn(move || {
        let mut line = Vec::new();
        reader.read_until(b'\n', &mut line).ok().filter(|n| *n > 0)?;
        Some(String::from_utf8_lossy(&line).into_owned())
    }))
}

/// What the person wrote first, as one short line. A bare slash or shell command names nothing.
fn first_words(items: Vec<Item>) -> Option<String> {
    items.into_iter().find_map(|item| match item {
        Item::Message(m) if m.role == Role::User && !m.sidechain => title(&m.text),
        _ => None,
    })
}

fn title(text: &str) -> Option<String> {
    let bare = text.starts_with("! ") || (text.starts_with('/') && !text.trim().contains(char::is_whitespace));
    let line = crate::sessions::visible(&text.split_whitespace().collect::<Vec<_>>().join(" "));
    (!bare && !line.is_empty()).then(|| {
        let mut short: String = line.chars().take(TITLE_CHARS).collect();
        if line.chars().count() > TITLE_CHARS {
            short.push('…');
        }
        short
    })
}

fn text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)?.as_str().filter(|s| !s.trim().is_empty())
}

fn claude(path: &Path, at: SystemTime, inside: &impl Fn(&Path) -> bool) -> Option<Conversation> {
    let id = Uuid::parse_str(path.file_stem()?.to_str()?).ok()?.to_string();
    let (mut cwd, mut words) = (None::<String>, None);
    for line in head(path)? {
        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
        // Started by a program (an SDK, `claude -p`), not by a person in a terminal.
        if text(&v, "entrypoint").is_some_and(|e| e.starts_with("sdk-")) {
            return None;
        }
        if cwd.is_none()
            && let Some(dir) = text(&v, "cwd")
        {
            if !inside(Path::new(dir)) {
                return None;
            }
            cwd = Some(dir.to_string());
        }
        words = words.or_else(|| first_words(parse::claude_line(&line)));
        if cwd.is_some() && words.is_some() {
            break;
        }
    }
    let title = claude_title(path).or_else(|| words.clone());
    // Without a message of the person there is nothing to continue.
    words?;
    Some(Conversation { tool: Tool::Claude, id, title: title?, cwd: cwd?, last_active_at: at.into() })
}

/// The name the person gave (`/rename`), else the one Claude Code made.
fn claude_title(path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(TAIL))).ok()?;
    let mut tail = Vec::new();
    file.take(TAIL).read_to_end(&mut tail).ok()?;
    let (mut given, mut made) = (None, None);
    for line in String::from_utf8_lossy(&tail).lines().filter(|l| l.contains("-title\"")) {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        match text(&v, "type") {
            Some("custom-title") => given = text(&v, "customTitle").and_then(title).or(given),
            Some("ai-title") => made = text(&v, "aiTitle").and_then(title).or(made),
            _ => {}
        }
    }
    given.or(made)
}

/// Thread names Codex keeps beside its transcripts; the last line of a thread wins.
fn codex_names(roots: &Roots) -> HashMap<String, String> {
    let Some(file) = roots.codex.parent().map(|d| d.join("session_index.jsonl")) else { return HashMap::new() };
    let all = std::fs::read_to_string(file).unwrap_or_default();
    all.lines()
        .filter_map(|l| {
            let v: Value = serde_json::from_str(l).ok()?;
            Some((text(&v, "id")?.to_string(), title(text(&v, "thread_name")?)?))
        })
        .collect()
}

fn codex(
    path: &Path,
    at: SystemTime,
    names: &HashMap<String, String>,
    inside: &impl Fn(&Path) -> bool,
) -> Option<Conversation> {
    let mut lines = head(path)?;
    let meta: Value = serde_json::from_str(&lines.next()?).ok()?;
    let (id, cwd) = codex_conversation(&meta)?;
    if !path.file_stem()?.to_str()?.ends_with(&id) || !inside(Path::new(&cwd)) {
        return None;
    }
    let words = lines.find_map(|l| first_words(parse::codex_line(&l)))?;
    let title = names.get(&id).cloned().unwrap_or(words);
    Some(Conversation { tool: Tool::Codex, id, title, cwd, last_active_at: at.into() })
}

/// Id and folder of a conversation a person had, from the first line of a rollout; `None` for
/// `codex exec`, a subagent's thread, and a thread another tool drives.
fn codex_conversation(meta: &Value) -> Option<(String, String)> {
    if text(meta, "type") != Some("session_meta") {
        return None;
    }
    let p = meta.get("payload")?;
    let id = Uuid::parse_str(text(p, "id")?).ok()?.to_string();
    let child = p.get("parent_thread_id").is_some_and(|v| !v.is_null())
        || text(p, "session_id").is_some_and(|root| root != id)
        || text(p, "thread_source").is_some_and(|s| s != "user");
    let person = matches!(text(p, "source"), Some("cli" | "vscode")) && text(p, "originator") != Some("Claude Code");
    (!child && person).then_some((id, text(p, "cwd")?.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const A: &str = "11111111-1111-4111-8111-111111111111";
    const B: &str = "22222222-2222-4222-8222-222222222222";

    struct Home(#[allow(dead_code)] tempfile::TempDir, Roots);

    fn home() -> Home {
        let dir = tempfile::tempdir().unwrap();
        let roots = Roots { claude: dir.path().join("claude/projects"), codex: dir.path().join("codex/sessions") };
        Home(dir, roots)
    }

    impl Home {
        fn claude(&self, cwd: &str, id: &str, lines: &[Value]) {
            let dir = self.1.claude.join(claude_dir_name(cwd));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(format!("{id}.jsonl")), jsonl(lines)).unwrap();
        }

        fn codex(&self, id: &str, meta: Value, lines: &[Value]) {
            let dir = self.1.codex.join("2026/12/28");
            std::fs::create_dir_all(&dir).unwrap();
            let mut all = vec![json!({"timestamp": AT, "type": "session_meta", "payload": meta})];
            all.extend_from_slice(lines);
            std::fs::write(dir.join(format!("rollout-2026-12-28T10-00-00-{id}.jsonl")), jsonl(&all)).unwrap();
        }

        fn list(&self) -> Vec<Conversation> {
            list(&self.1, Path::new("/w/app"), |p| p.starts_with("/w/app"))
        }
    }

    const AT: &str = "2026-12-28T10:00:00Z";

    fn jsonl(lines: &[Value]) -> String {
        lines.iter().map(|l| format!("{l}\n")).collect()
    }

    fn said(cwd: &str, entry: &str, what: &str) -> Value {
        json!({"type": "user", "uuid": "u", "timestamp": AT, "cwd": cwd, "entrypoint": entry,
               "message": {"role": "user", "content": what}})
    }

    fn typed(what: &str) -> Value {
        json!({"timestamp": AT, "type": "response_item",
               "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": what}]}})
    }

    #[test]
    fn a_claude_conversation_is_named_by_the_person_then_claude_then_its_first_words() {
        let h = home();
        let first = said("/w/app", "cli", "로그인이\n안 돼요");
        let made = json!({"type": "ai-title", "aiTitle": "로그인 고치기"});
        let given = json!({"type": "custom-title", "customTitle": "내 이름"});
        let title = |lines: &[Value]| {
            h.claude("/w/app", A, lines);
            h.list().remove(0).title
        };
        assert_eq!(title(&[said("/w/app", "cli", "/clear"), first.clone()]), "로그인이 안 돼요");
        assert_eq!(title(&[first.clone(), made.clone()]), "로그인 고치기");
        assert_eq!(title(&[first, given, made]), "내 이름");
    }

    #[test]
    fn only_conversations_a_person_had_in_the_folder_are_found() {
        let h = home();
        h.claude("/w/app", A, &[said("/w/app", "sdk-py", "자동")]);
        assert!(h.list().is_empty(), "started by a program");
        h.claude("/w/app", A, &[said("/w/app", "cli", "/model")]);
        assert!(h.list().is_empty(), "nothing said");
        // The folder name alone cannot tell `/w/app-x` from `/w/app/x`.
        h.claude("/w/app-x", A, &[said("/w/app-x", "cli", "다른 폴더")]);
        assert!(h.list().is_empty());
        h.claude("/w/app/x", B, &[said("/w/app/x", "cli", "아래 폴더")]);
        assert_eq!(h.list().iter().map(|c| (c.id.as_str(), c.cwd.as_str())).collect::<Vec<_>>(), [(B, "/w/app/x")]);
    }

    #[test]
    fn codex_threads_of_programs_and_subagents_are_left_out() {
        let h = home();
        let meta = |extra: Value| {
            let mut m = json!({"id": A, "cwd": "/w/app", "source": "cli", "originator": "codex-tui"});
            m.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            m
        };
        let found = |extra: Value| {
            h.codex(A, meta(extra), &[typed("테스트 추가해줘")]);
            h.list()
        };
        assert_eq!(found(json!({}))[0].title, "테스트 추가해줘");
        for left_out in [
            json!({"source": "exec"}),
            json!({"source": {"subagent": "review"}}),
            json!({"parent_thread_id": B}),
            json!({"originator": "Claude Code", "source": "vscode"}),
            json!({"cwd": "/w/other"}),
        ] {
            assert!(found(left_out.clone()).is_empty(), "{left_out}");
        }
        found(json!({}));
        std::fs::write(
            h.1.codex.parent().unwrap().join("session_index.jsonl"),
            jsonl(&[json!({"id": A, "thread_name": "옛 이름"}), json!({"id": A, "thread_name": "새 이름"})]),
        )
        .unwrap();
        assert_eq!(h.list()[0].title, "새 이름");
    }

    #[test]
    fn one_conversation_is_found_by_a_real_id_only() {
        let h = home();
        h.claude("/w/other", A, &[said("/w/other", "cli", "안녕하세요")]);
        assert_eq!(one(&h.1, Tool::Claude, A).unwrap().cwd, "/w/other");
        assert_eq!(one(&h.1, Tool::Claude, B), None);
        assert_eq!(one(&h.1, Tool::Claude, "../x"), None);
        assert_eq!(one(&h.1, Tool::Codex, A), None);
    }
}
