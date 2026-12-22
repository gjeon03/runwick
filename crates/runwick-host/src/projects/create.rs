//! `projects.create`: a new folder, optionally a git repository with one empty commit, opened as
//! a project exactly like `projects.open`.

use super::{canonical_dir, open_folder};
use crate::git;
use crate::store::Store;
use runwick_core::api::projects::{CreateFolder, Created, folder_name_problem};
use runwick_core::rpc::RpcError;
use std::path::Path;

/// Make the folder `p.name` in `p.parent` and open it as a project. Refuses a name that is taken;
/// with `p.git`, the git steps that fail are reported in `note` and the folder stays.
pub async fn create_folder(store: &Store, p: &CreateFolder) -> Result<Created, RpcError> {
    create_with(store, p, &[]).await
}

/// [`create_folder`] with extra environment for the git runs (tests: a git config of their own).
async fn create_with(store: &Store, p: &CreateFolder, git_env: &[(&str, &str)]) -> Result<Created, RpcError> {
    if let Some(problem) = folder_name_problem(&p.name) {
        return Err(RpcError::invalid(problem));
    }
    let target = canonical_dir(&p.parent)?.join(p.name.trim());
    if let Ok(meta) = std::fs::symlink_metadata(&target) {
        return Err(taken(meta.is_dir()));
    }
    std::fs::create_dir(&target).map_err(|e| match e.kind() {
        std::io::ErrorKind::AlreadyExists => taken(target.is_dir()),
        _ => RpcError::invalid(format!("폴더를 만들지 못했어요: {e}")),
    })?;
    let note = if p.git { start_repository(&target, git_env).await } else { None };
    match open_folder(store, &target.to_string_lossy()) {
        Ok(opened) => Ok(Created { opened, note }),
        Err(e) => {
            // Everything in it was made by this call.
            let _ = std::fs::remove_dir_all(&target);
            Err(e)
        }
    }
}

fn taken(is_dir: bool) -> RpcError {
    RpcError::invalid(if is_dir {
        "이미 있는 폴더예요. 폴더 열기로 추가해 주세요"
    } else {
        "같은 이름의 파일이 있어요"
    })
}

/// `git init` and an empty first commit, with the person's own git settings (branch name, author);
/// hooks stay off and the commit is not signed (`git::HARDEN`). Returns what did not happen.
async fn start_repository(dir: &Path, env: &[(&str, &str)]) -> Option<String> {
    if let Err(e) = run(dir, &["init", "-q"], env).await {
        return Some(format!("git 저장소를 만들지 못했어요: {e}"));
    }
    let commit = run(dir, &["commit", "--allow-empty", "-q", "-m", "Initial commit"], env).await;
    commit.err().map(|e| format!("첫 커밋을 만들지 못했어요: {e}"))
}

/// Run git; the error is git's own reason (its `fatal:` line when there is one).
async fn run(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Result<(), String> {
    let mut cmd = git::safe_git(dir, args).await?;
    let out = cmd.envs(env.iter().copied()).output().await.map_err(|e| format!("git을 실행하지 못했어요: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    let lines: Vec<&str> = err.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let reason = lines.iter().find_map(|l| l.strip_prefix("fatal:")).or(lines.first().copied());
    Err(reason.map(str::trim).unwrap_or("알 수 없는 오류").to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projects::list_projects;
    use runwick_core::api::projects::CreateFolder;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output};

    const AUTHOR: &[(&str, &str)] = &[
        ("GIT_AUTHOR_NAME", "t"),
        ("GIT_AUTHOR_EMAIL", "t@example.com"),
        ("GIT_COMMITTER_NAME", "t"),
        ("GIT_COMMITTER_EMAIL", "t@example.com"),
    ];

    /// A parent folder, a git config of its own (never the person's), and an empty store.
    struct Fixture {
        _tmp: tempfile::TempDir,
        parent: PathBuf,
        global: PathBuf,
        store: Store,
    }

    fn fixture(git_config: &str) -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path().join("parent");
        std::fs::create_dir(&parent).unwrap();
        let global = tmp.path().join("gitconfig");
        std::fs::write(&global, git_config).unwrap();
        Fixture { parent: parent.canonicalize().unwrap(), global, store: Store::open_in_memory().unwrap(), _tmp: tmp }
    }

    impl Fixture {
        async fn create(&self, name: &str, git: bool, author: bool) -> Result<Created, RpcError> {
            let global = self.global.to_string_lossy().to_string();
            let mut env = vec![("GIT_CONFIG_GLOBAL", global.as_str()), ("GIT_CONFIG_NOSYSTEM", "1")];
            if author {
                env.extend(AUTHOR);
            }
            let p = CreateFolder { parent: self.parent.to_string_lossy().into(), name: name.into(), git };
            create_with(&self.store, &p, &env).await
        }

        fn projects(&self) -> usize {
            list_projects(&self.store).unwrap().len()
        }
    }

    impl Fixture {
        /// git as the test sees it: the fixture's own config, never the person's.
        fn git(&self, dir: &Path, args: &[&str]) -> Output {
            Command::new("git")
                .args(args)
                .current_dir(dir)
                .env("GIT_CONFIG_GLOBAL", &self.global)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .envs(AUTHOR.iter().copied())
                .output()
                .unwrap()
        }

        fn git_ok(&self, dir: &Path, args: &[&str]) -> String {
            let out = self.git(dir, args);
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        }
    }

    #[tokio::test]
    async fn makes_a_repository_with_one_empty_commit_and_opens_it() {
        let f = fixture("");
        let made = f.create(" 새 프로젝트 ", true, true).await.unwrap();
        let dir = f.parent.join("새 프로젝트");
        assert!(dir.is_dir());
        assert_eq!(f.git_ok(&dir, &["rev-list", "--count", "HEAD"]), "1");
        assert_eq!(f.git_ok(&dir, &["log", "-1", "--format=%s"]), "Initial commit");
        assert_eq!(f.git_ok(&dir, &["status", "--porcelain"]), "");
        assert!(made.opened.created);
        assert_eq!(made.opened.project.root, dir.to_string_lossy());
        assert!(made.opened.project.is_git);
        assert_eq!(made.note, None);
        assert_eq!(f.projects(), 1);
    }

    #[tokio::test]
    async fn a_plain_folder_has_no_git() {
        let f = fixture("");
        let made = f.create("plain", false, true).await.unwrap();
        assert!(f.parent.join("plain").is_dir());
        assert!(!f.parent.join("plain/.git").exists());
        assert!(!made.opened.project.is_git);
        assert_eq!(made.note, None);
    }

    #[tokio::test]
    async fn a_taken_name_is_refused_and_nothing_is_registered() {
        let f = fixture("");
        std::fs::create_dir(f.parent.join("taken")).unwrap();
        std::fs::write(f.parent.join("memo.txt"), "x").unwrap();
        let e = f.create("taken", true, true).await.unwrap_err();
        assert_eq!(e.message, "이미 있는 폴더예요. 폴더 열기로 추가해 주세요");
        let e = f.create("memo.txt", true, true).await.unwrap_err();
        assert_eq!(e.message, "같은 이름의 파일이 있어요");
        assert!(!f.parent.join("taken/.git").exists());
        assert_eq!(f.projects(), 0);
    }

    #[tokio::test]
    async fn bad_names_and_missing_parents_make_nothing() {
        let f = fixture("");
        for name in ["", "a/b", ".."] {
            assert!(f.create(name, true, true).await.is_err(), "{name:?}");
        }
        let p = CreateFolder { parent: "/definitely/not/here".into(), name: "x".into(), git: true };
        let e = create_with(&f.store, &p, AUTHOR).await.unwrap_err();
        assert!(e.message.contains("폴더를 찾을 수 없어요"), "{}", e.message);
        assert_eq!(std::fs::read_dir(&f.parent).unwrap().count(), 0);
        assert_eq!(f.projects(), 0);
    }

    #[tokio::test]
    async fn without_an_author_the_repository_stays_and_says_why() {
        let f = fixture("[user]\n\tuseConfigOnly = true\n");
        let made = f.create("nobody", true, false).await.unwrap();
        let dir = f.parent.join("nobody");
        assert!(dir.join(".git").is_dir());
        assert!(!f.git(&dir, &["rev-parse", "-q", "--verify", "HEAD"]).status.success());
        let note = made.note.unwrap();
        assert!(note.starts_with("첫 커밋을 만들지 못했어요"), "{note}");
        assert_eq!(f.projects(), 1);
    }

    #[tokio::test]
    async fn a_repository_inside_another_becomes_its_own_project() {
        let f = fixture("");
        f.git_ok(&f.parent, &["init", "-q"]);
        f.git_ok(&f.parent, &["commit", "--allow-empty", "-q", "-m", "outer"]);
        let made = f.create("inner", true, true).await.unwrap();
        assert_eq!(made.opened.project.root, f.parent.join("inner").to_string_lossy());
        assert_eq!(f.git_ok(&f.parent.join("inner"), &["rev-list", "--count", "HEAD"]), "1");
    }

    #[tokio::test]
    async fn a_failed_registration_removes_the_new_folder() {
        let f = fixture("");
        f.store.with(|c| c.execute_batch("DROP TABLE workspaces")).unwrap();
        assert!(f.create("x", true, true).await.is_err());
        assert!(!f.parent.join("x").exists());
    }
}
