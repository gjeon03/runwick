//! Whether the person told Claude Code that a folder can be trusted. In a terminal it asks before
//! it runs what the folder brings (hooks, MCP servers); with `-p`, as a chat runs, it never asks
//! and runs them. So a chat needs a folder for which the question was answered. This only reads
//! what Claude Code saved. Checked with 2.1.355: it saves the answer for the main folder of the
//! repository, also from a worktree or a folder in it; outside a repository a folder above counts.
//! Codex leaves out what an untrusted folder brings, so it needs no such check (see `codex.rs` on
//! how not to make it trust one).

use crate::git;
use crate::mcp::config::Files;
use crate::store::Store;
use runwick_core::api::sessions::{Session, Tool};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub const ASK_FIRST: &str =
    "Claude Code에 이 폴더를 믿어도 된다고 아직 답하지 않았어요. 터미널에서 먼저 답한 뒤 채팅으로 바꿔 주세요";

/// Whether the terminal has to ask about the folder of a session before a chat runs in it. The
/// folder of the assistant is Runwick's own, and nothing is asked when everything is allowed. Reads files and may wait for the login environment.
pub fn asks_first(store: &Store, s: &Session) -> bool {
    s.tool == Tool::Claude
        && crate::prefs::ask_first(store)
        && !crate::assistant::is_assistant(store, s)
        && !trusted(&Files::from_login_env().claude_json, Path::new(&s.cwd))
}

fn trusted(config: &Path, cwd: &Path) -> bool {
    let saved = std::fs::read(config).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    let (Some(saved), Ok(cwd)) = (saved, cwd.canonicalize()) else { return false };
    let accepted = |dir: &Path| saved["projects"][dir.to_string_lossy().as_ref()]["hasTrustDialogAccepted"] == true;
    match git::find_repo_root(&cwd) {
        Some(root) => accepted(&root) || owner(&root).is_some_and(|main| accepted(&main)),
        None => cwd.ancestors().any(accepted),
    }
}

/// The main folder of the repository a worktree belongs to. What the worktree says is not enough,
/// since anybody can write it into a folder they give away: the repository has to know it too.
fn owner(root: &Path) -> Option<PathBuf> {
    let main = git::main_worktree_root(root)?;
    let known = git::git_dir(root)?.canonicalize().ok()?;
    if known.parent()? != main.join(".git/worktrees") {
        return None;
    }
    // A link would be the file of the real worktree, which the repository knows.
    let own = root.join(".git");
    if !std::fs::symlink_metadata(&own).ok()?.is_file() {
        return None;
    }
    let back = std::fs::read_to_string(known.join("gitdir")).ok()?;
    (known.join(back.trim()).canonicalize().ok()? == own.canonicalize().ok()?).then_some(main)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    #[test]
    fn trust_is_that_of_the_repository_or_of_a_folder_above() {
        let made = std::env::temp_dir().join(format!("runwick-trust-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&made).unwrap();
        let base = made.canonicalize().unwrap();
        for dir in ["repo/.git/worktrees/tree", "repo/sub", "tree", "plain/sub", "plain/nested/.git", "other"] {
            fs::create_dir_all(base.join(dir)).unwrap();
        }
        let tree = base.join("repo/.git/worktrees/tree");
        fs::write(base.join("tree/.git"), format!("gitdir: {}\n", tree.display())).unwrap();
        fs::write(tree.join("commondir"), "../..\n").unwrap();
        fs::write(tree.join("gitdir"), format!("{}\n", base.join("tree/.git").display())).unwrap();
        let config = base.join("claude.json");
        let ok = |dir: &str| trusted(&config, &base.join(dir));
        assert!(!ok("repo"), "no file yet");
        let yes = json!({"hasTrustDialogAccepted": true});
        let no = json!({"hasTrustDialogAccepted": false});
        let at = |dir: &str| base.join(dir).to_string_lossy().to_string();
        fs::write(&config, json!({"projects": {at("repo"): yes, at("plain"): yes, at("other"): no}}).to_string())
            .unwrap();
        for dir in ["repo", "repo/sub", "tree", "plain", "plain/sub"] {
            assert!(ok(dir), "{dir}");
        }
        for dir in ["other", "plain/nested", "gone"] {
            assert!(!ok(dir), "{dir}");
        }
        // A folder cannot say by itself that it belongs to a trusted repository.
        let repo = base.join("repo/.git");
        let claims = |dir: &str, text: String| {
            fs::create_dir_all(base.join(dir)).unwrap();
            fs::write(base.join(dir).join(".git"), format!("gitdir: {text}\n")).unwrap();
        };
        claims("fake/direct", repo.display().to_string());
        claims("fake/worktree", tree.display().to_string());
        let own = base.join("fake/own/.git");
        fs::create_dir_all(&own).unwrap();
        fs::write(own.join("commondir"), repo.display().to_string()).unwrap();
        fs::write(own.join("gitdir"), own.display().to_string()).unwrap();
        fs::create_dir_all(base.join("fake/link")).unwrap();
        std::os::unix::fs::symlink(&repo, base.join("fake/link/.git")).unwrap();
        fs::create_dir_all(base.join("fake/file")).unwrap();
        std::os::unix::fs::symlink(base.join("tree/.git"), base.join("fake/file/.git")).unwrap();
        for dir in ["fake/direct", "fake/worktree", "fake/own", "fake/link", "fake/file"] {
            assert!(!ok(dir), "{dir}");
        }
        fs::write(&config, "{").unwrap();
        assert!(!ok("repo"), "a file that cannot be read trusts nothing");
        fs::remove_dir_all(base).unwrap();
    }
}
