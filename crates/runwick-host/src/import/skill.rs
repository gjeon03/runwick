//! The skill that lets Claude Code and Codex in a terminal understand "continue this in Runwick".
//! Written into the CLIs' own folders, so only when the person turned it on.

use crate::records::locate::Roots;
use runwick_core::api::import::SkillState;
use runwick_core::rpc::RpcError;
use std::path::{Path, PathBuf};

const NAME: &str = "runwick-import";
/// Tells our file from one the person wrote.
const MARK: &str = "<!-- written by Runwick: 설정 > 일반 > 터미널에서 가져오기 -->";

fn files(roots: &Roots) -> Vec<PathBuf> {
    [&roots.claude, &roots.codex]
        .into_iter()
        .filter_map(|r| r.parent())
        .map(|cli| cli.join("skills").join(NAME).join("SKILL.md"))
        .collect()
}

fn ours(file: &Path) -> bool {
    std::fs::read_to_string(file).is_ok_and(|s| s.contains(MARK))
}

fn content(command: &Path) -> String {
    let command = command.to_string_lossy().replace('\'', r"'\''");
    format!(
        "---
name: {NAME}
description: Hand this conversation over to the Runwick app so the person can continue it there. Use only when the person asks for it, e.g. \"이 대화를 Runwick에서 이어서 하게 해줘\", \"Runwick으로 가져가줘\", \"continue this in Runwick\".
---
{MARK}

1. Run exactly this command, once: `'{command}' import`
2. If it succeeds, tell the person in one or two sentences: press 가져오기 in the Runwick window, then
   end this conversation here (`/exit`). It opens in Runwick as soon as this CLI has ended.
3. If it fails, tell the person what it printed. They can also do it in Runwick itself: the menu next
   to ＋ › 터미널 대화 가져오기….

Do not end the conversation yourself, and do not run the command again unless the person asks.
"
    )
}

pub fn state(roots: &Roots) -> SkillState {
    let files = files(roots);
    SkillState {
        on: files.iter().any(|f| ours(f)),
        files: files.iter().map(|f| f.to_string_lossy().into_owned()).collect(),
    }
}

pub fn set(roots: &Roots, command: &Path, on: bool) -> Result<SkillState, RpcError> {
    let fail = |f: &Path, e: std::io::Error| {
        RpcError::internal(format!("{} 파일을 바꾸지 못했어요: {e}", f.to_string_lossy()))
    };
    let files = files(roots);
    if on && let Some(taken) = files.iter().find(|f| f.exists() && !ours(f)) {
        return Err(RpcError::invalid(format!("같은 이름의 다른 스킬이 이미 있어요: {}", taken.to_string_lossy())));
    }
    for file in &files {
        let dir = file.parent().unwrap_or(file);
        if on {
            std::fs::create_dir_all(dir)
                .and_then(|()| std::fs::write(file, content(command)))
                .map_err(|e| fail(file, e))?;
        } else if ours(file) {
            std::fs::remove_file(file).map_err(|e| fail(file, e))?;
            // Only when nothing else is in it.
            let _ = std::fs::remove_dir(dir);
        }
    }
    Ok(state(roots))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roots(dir: &Path) -> Roots {
        Roots { claude: dir.join("claude/projects"), codex: dir.join("codex/sessions") }
    }

    #[test]
    fn it_is_written_when_turned_on_and_gone_when_turned_off() {
        let dir = tempfile::tempdir().unwrap();
        let r = roots(dir.path());
        assert!(!state(&r).on);
        assert!(set(&r, Path::new("/home/me/it's/bin/runwick"), true).unwrap().on);
        for file in ["claude/skills/runwick-import/SKILL.md", "codex/skills/runwick-import/SKILL.md"] {
            let text = std::fs::read_to_string(dir.path().join(file)).unwrap();
            assert!(text.starts_with("---\nname: runwick-import\n"), "{text}");
            assert!(text.contains(r"`'/home/me/it'\''s/bin/runwick' import`"), "{text}");
        }
        assert!(!set(&r, Path::new("/x"), false).unwrap().on);
        assert!(!dir.path().join("claude/skills/runwick-import").exists());
        assert!(dir.path().join("claude/skills").exists(), "the folder of the person's skills stays");
    }

    #[test]
    fn a_skill_of_the_person_is_never_touched() {
        let dir = tempfile::tempdir().unwrap();
        let r = roots(dir.path());
        let own = dir.path().join("codex/skills/runwick-import/SKILL.md");
        std::fs::create_dir_all(own.parent().unwrap()).unwrap();
        std::fs::write(&own, "mine").unwrap();
        assert!(set(&r, Path::new("/x"), true).is_err());
        assert!(!dir.path().join("claude/skills").exists(), "nothing was written");
        set(&r, Path::new("/x"), false).unwrap();
        assert_eq!(std::fs::read_to_string(&own).unwrap(), "mine");
    }
}
