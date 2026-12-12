# Runwick 비서 1단계 구현 계획

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `⌘J`로 여는 비서 세션이 `runwick ctl`로 프로젝트·worktree·세션·노트를 다루고, 한 일과 확인 요청을 Runwick 카드로 보여 준다.

**Architecture:** 비서는 숨은 시스템 프로젝트(`kind = assistant`, 폴더 `<RUNWICK_HOME>/assistant`)의 일반 CLI 세션이다. 호스트의 새 모듈 `assistant`가 `ctl.*` 요청을 받는다. 부른 프로세스가 비서 세션인지 확인하고, 기존 기능 함수를 부르고, 카드를 남긴다. 창은 우측 패널의 `비서` 탭에 기존 터미널과 카드 띠를 그린다.

**Tech Stack:** Rust 2024 workspace, tokio, rusqlite(SQLite), clap 4, egui/eframe 0.37, alacritty_terminal 0.26. 새 의존성은 없다.

**Spec:** [docs/assistant.md](../../assistant.md) (결정: [docs/decisions.md](../../decisions.md) 2026-12-11 Runwick 비서)

## Global Constraints

- 빌드: `DEVELOPER_DIR=/Library/Developer/CommandLineTools cargo clippy --workspace --all-targets -- -D warnings`와 `cargo test --workspace --no-fail-fast`가 작업마다 통과해야 한다.
- 시험과 직접 실행은 임시 `RUNWICK_HOME`만 쓴다. 실제 `~/.runwick`에 쓰지 않는다.
- Runwick은 사용자의 CLI 설정 파일(`~/.claude.json`, `~/.codex/config.toml`)을 고치지 않는다. CLI의 폴더 신뢰·권한 질문에 대신 답하지 않는다.
- **비서 세션**은 비서 프로젝트에 있고 `parent_id`가 없는 세션이다. 비서 폴더에서 위임받은 작업자는 비서가 아니다.
- `ctl.*`은 호스트가 프로세스로 판별한 **비서 세션만** 부른다. 창, 확인되지 않은 클라이언트, 일반 세션은 `codes::DENIED`로 거절한다.
- 비서가 할 수 없는 일: 환경변수·비밀값, MCP·설정, GitHub 동기화·백업, 기기, 실행 관리자 종료·업데이트, 역할 편집. 이에 해당하는 `ctl` 명령을 만들지 않는다.
- 확인이 필요한 일: 실행 멈추기, 보관, worktree 지우기, 노트 지우기, 비서 것이 아닌 세션에 입력하기, 자동 배정 한도(`collab::guidance::load(&store).auto_limit`)를 넘는 세션 시작·위임. 답을 **300초** 기다리고, 거절·시간 초과는 새 오류 코드 `codes::DECLINED`(`"declined"`)로 돌려준다.
- 비서 탭 폭: 기본 **560**, 최소 **480**, 최대 `RIGHT_PANEL_MAX`(640). 다른 탭의 폭과 따로 기억한다.
- 단축키는 `⌘J`. 기본 CLI는 Claude Code이고, Codex를 고르면 권한 상승 제약을 알린다.
- 화면 글은 한국어다. CLI 메시지는 `agent.rs`처럼 "한국어 / English"로 적는다. 앱과 코드 어디에도 이전 앱 이름을 쓰지 않는다.
- 커밋 메시지는 `type: 한국어 설명`이다. Co-Authored-By를 넣지 않고, `--no-verify`를 쓰지 않는다.

## Review Focus

- 같은 분에 만든 세션들: UUID v7은 앞 8자리가 시각이라 `s:` 짧은 참조가 겹친다. 짧은 참조는 **끝 8자리**(무작위 부분)로 만들고 찾는다. → Task 4
- 확인 카드를 기다리는 동안 CLI가 먼저 끊긴다: `agent.rs`의 기본 읽기 제한은 120초인데 확인 대기는 300초다. 확인이 필요할 수 있는 명령은 더 길게 기다려야 한다. → Task 9
- 기다리던 중 실행 관리자가 다시 시작됐다: 답할 상대가 없는 `확인 대기` 카드가 영원히 남는다. 시작할 때 `시간 초과`로 바꾼다. → Task 5
- 숨은 비서 프로젝트가 사이드바, 명령 검색, 시작 화면, 다른 컴퓨터의 "연결 안 됨" 목록에 새어 나온다. → Task 1, 2
- 사용자가 `AGENTS.md`를 고치거나 지웠다: 다음 실행에서 덮어쓰거나 되살리면 안 된다. → Task 1

## 이 계획에 넣지 않는 것

- 설계 §8.4~§8.9(끌어다 놓기, `비서에게 묻기`, 칩, 지켜보기, 글자 링크, 레시피, `runwick://`)와 §13.3 화면은 2~4단계다.
- 사용자 안내서(`AGENTS.md`)의 GitHub 동기화. D3에서 넣기로 정했지만, 지금 동기화는 데이터베이스 기록만 다룬다. 두 컴퓨터에서 따로 고친 파일을 합치는 규칙이 먼저 필요하고 "덮어쓰지 않는다"와도 부딪힌다. 2단계에서 규칙을 정한다. 비서 대화 동기화는 Task 2에서 한다.
- `ctl project group`은 2단계로 미룬다. 그룹 API가 따로 있어서 1단계 명령 묶음에 꼭 필요하지 않다.
- 비서 세션을 가운데 탭으로 크게 보기. 한 터미널을 두 곳에 그리는 구조가 없어서 2단계에서 다룬다.

## 파일 구조

| 파일 | 책임 |
| --- | --- |
| `crates/runwick-core/src/api/assistant.rs` (새) | 창이 부르는 `assistant.*` 요청과 카드·이동 타입 |
| `crates/runwick-core/src/api/ctl.rs` (새) | 비서가 부르는 `ctl.*` 요청과 매개변수 타입 |
| `crates/runwick-host/src/assistant/mod.rs` (새) | 등록, 마이그레이션, 폴더·프로젝트 보장(`ensure`), 대화 시작·이어받기 |
| `…/assistant/guidance.rs` (새) | 실행할 때 넣는 비서 안내문 |
| `…/assistant/gate.rs` (새) | 부른 쪽이 비서 세션인지 확인 |
| `…/assistant/refs.rs` (새) | `p:` `w:` `s:` `n:` 참조 만들기와 찾기 |
| `…/assistant/cards.rs` (새) | 카드 저장, 확인 대기, 취소 |
| `…/assistant/ctl.rs` (새) | `ctl.*` 처리기. 기존 기능 함수를 부르고 카드를 남긴다 |
| `crates/runwick-host/tests/assistant_flow.rs` (새) | 요청 수준 흐름 시험 |
| `crates/runwick/src/ctl.rs` (새) | `runwick ctl` 명령과 출력 |
| `crates/runwick-app/src/views/assistant/{mod,panel,cards,focus,show}.rs` (새) | 비서 탭, 카드 띠, 초점 알림, 이동 |
| 고치는 파일 | `api/projects.rs`, `api/mod.rs`, `rpc.rs`, `paths.rs`, `store.rs`, `projects.rs`, `router.rs`, `collab/{mod,guidance}.rs`, `sessions/mod.rs`, `sync/kinds/projects.rs`, 앱의 `state.rs`, `shell/{right,keys,titlebar,palette,actions,data}.rs`, `views/mod.rs`, `views/settings/general.rs`, `app.rs`, `crates/runwick/src/{main,agent}.rs` |

---

### Task 1: 비서 폴더와 숨은 프로젝트

**Files:**
- Create: `crates/runwick-host/src/assistant/mod.rs`
- Modify: `crates/runwick-core/src/api/projects.rs:14-38`, `crates/runwick-core/src/paths.rs`, `crates/runwick-host/src/projects.rs:93`(`project_from_row`), `crates/runwick-host/src/store.rs:13-36`(`all_migrations` 끝), `crates/runwick-host/src/lib.rs`(모듈 선언), `crates/runwick-app/src/shell/data.rs:39-41`
- Test: 각 파일의 `mod tests`

**Interfaces:**
- Produces:
  - core: `#[derive(Default)] #[serde(rename_all = "snake_case")] pub enum ProjectKind { #[default] Normal, Assistant }`, `Project { …, #[serde(default)] pub kind: ProjectKind }`
  - core: `paths::assistant_dir() -> PathBuf` (`home()/assistant`)
  - host: `pub const MIGRATIONS: &[Migration]` (첫 항목은 아래), `pub const ASSISTANT_NAME: &str = "Runwick 비서"`, `pub fn ensure(host: &Arc<Host>) -> Result<(Project, Workspace), RpcError>`

마이그레이션 첫 항목(`all_migrations`의 **맨 끝**에 모듈 목록으로 더한다):

```sql
-- "assistant_1_project_kind"
ALTER TABLE projects ADD COLUMN kind TEXT NOT NULL DEFAULT 'normal';
```

- [ ] **Step 1: 실패하는 시험 쓰기** (`assistant/mod.rs` `mod tests`, `Store::open_in_memory` + 임시 `RUNWICK_HOME`)
  - `ensure_creates_the_folder_guides_and_one_project`: `ensure`를 두 번 부르면 같은 프로젝트 id다. `kind == Assistant`, `name == "Runwick 비서"`, `root == assistant_dir()`. `AGENTS.md`가 있고, `CLAUDE.md`의 내용이 정확히 `"@AGENTS.md\n"`이다. `.claude/settings.json`의 `permissions.allow`는 `where`, `projects`, `sessions`, `search`, `read`, `show`, `wait`마다 `Bash(runwick ctl <이름>)`과 `Bash(runwick ctl <이름> *)`만 담는다(D6). `.runwick-created`가 있다.
  - `ensure_keeps_the_persons_guides`: `AGENTS.md`를 고친 뒤 `ensure` → 내용 그대로. `AGENTS.md`와 `CLAUDE.md`를 지운 뒤 `ensure` → 다시 생기지 않는다.
  - `an_existing_home_folder_keeps_its_kind`: 다른 폴더를 연 일반 프로젝트는 `kind == Normal`이다.
- [ ] **Step 2: 실패 확인** — `cargo test -p runwick-host assistant::tests` → 컴파일 실패.
- [ ] **Step 3: 구현** — `ensure`는 이렇게 한다.
  - `assistant_dir()`를 만든다. `.runwick-created`가 없을 때만 `AGENTS.md`(첫 줄 `# 내 비서 안내`, 둘째 줄 "Runwick 비서에게 늘 지킬 것을 적어 두세요."), `CLAUDE.md`, `.claude/settings.json`을 쓰고 표시 파일을 만든다.
  - `SELECT`로 `kind='assistant'`이고 root가 같은 프로젝트를 찾는다. 없으면 `projects::open_folder`로 만든 뒤 `UPDATE projects SET kind='assistant', name=?`를 한다.
  - `project_from_row`는 `kind`를 읽는다. 모르는 값은 `Normal`로 본다.
- [ ] **Step 4: 앱에서 숨기기** — `data::visible_projects`가 `!p.archived && p.kind == ProjectKind::Normal`만 돌려준다. `data.rs` 시험 `visible_projects_hides_the_assistant`를 더한다.
- [ ] **Step 5: 통과 확인** — `cargo test -p runwick-host assistant::tests && cargo test -p runwick-app visible_projects` → PASS.
- [ ] **Step 6: 커밋** — `feat: 비서 폴더와 숨은 시스템 프로젝트 추가`

### Task 2: 동기화에서 비서 프로젝트 다루기

**Files:**
- Modify: `crates/runwick-host/src/sync/kinds/projects.rs` (`render` :48, `apply` :101, `unlinked` :260)
- Test: `crates/runwick-host/src/sync/mod.rs`의 `mod tests` (다른 컴퓨터를 흉내 내는 기존 시험 옆)

**Interfaces:**
- Consumes: Task 1의 `ProjectKind`, `kind` 열
- Produces: `projects/<id>.json`에 `"kind": "normal" | "assistant"`. 없으면 `normal`로 읽는다.

- [ ] **Step 1: 실패하는 시험 쓰기**
  - `assistant_projects_sync_with_their_kind`: 컴퓨터 A의 비서 프로젝트와 세션을 내보내고 B에 적용한다. B에 `kind == Assistant`로 들어오고, 세션 기록도 들어온다. B 자신의 비서 프로젝트는 그대로 남아 둘 다 있다.
  - `another_computers_assistant_is_never_unlinked`: B의 `sync.unlinked` 목록(`unlinked()`)에 A의 비서 프로젝트가 없다.
  - `old_project_files_without_a_kind_stay_normal`: `kind`가 없는 JSON은 `Normal`이 된다.
- [ ] **Step 2: 실패 확인** — `cargo test -p runwick-host sync` → 새 시험 FAIL.
- [ ] **Step 3: 구현** — `render`의 SQL과 JSON에 `kind`를 넣는다. `apply`가 `kind`를 저장한다. `unlinked`의 SQL에 `AND kind = 'normal'`을 더한다.
- [ ] **Step 4: 통과 확인** — `cargo test -p runwick-host sync` → PASS.
- [ ] **Step 5: 커밋** — `feat: 동기화가 비서 프로젝트 종류를 함께 옮기고 연결 안 됨 목록에서 빼기`

### Task 3: 비서 대화 시작과 실행 안내

**Files:**
- Create: `crates/runwick-core/src/api/assistant.rs`, `crates/runwick-host/src/assistant/guidance.rs`
- Modify: `crates/runwick-core/src/api/mod.rs`, `crates/runwick-host/src/assistant/mod.rs`, `crates/runwick-host/src/router.rs:85-107`(`build`), `crates/runwick-host/src/collab/guidance.rs:111-114`(`install` 안의 hook)
- Test: `assistant/guidance.rs`, `crates/runwick-host/tests/assistant_flow.rs`(새, `tests/collab_flow.rs`의 `T` 하네스와 가짜 CLI를 옮겨 쓴다)

**Interfaces:**
- Consumes: `assistant::ensure` (Task 1), `sessions::start_session`
- Produces (core `api/assistant.rs`):
  - `pub struct AssistantState { pub project_id: Option<ProjectId>, pub workspace_id: Option<WorkspaceId>, pub conversations: Vec<SessionInfo> }` — 대화는 모든 비서 프로젝트의 보관되지 않은 세션이고 최신순
  - `pub struct StartAssistant { pub tool: Tool, #[serde(default)] pub inherit_from: Option<SessionId>, pub cols: u16, pub rows: u16 }`
  - `method!(AssistantGet, "assistant.get", () => AssistantState, [topic::PROJECTS, topic::SESSIONS]);`
  - `method!(AssistantStart, "assistant.start", StartAssistant => SessionInfo);`
- Produces (host): `pub fn register(r: &mut Router)`, `pub fn is_assistant(store: &Store, session: &Session) -> bool`, `assistant::guidance::text(tool: Tool) -> Option<String>`
- Produces (마이그레이션 `assistant_2_ownership`): `CREATE TABLE assistant_owned (session_id BLOB PRIMARY KEY, assistant_id BLOB NOT NULL);`

`ASSISTANT_GUIDANCE` (그대로 쓴다):

```text
You are the Runwick assistant: the person's helper for running Runwick itself, not a coding session inside one project. Your folder holds only the person's notes for you (AGENTS.md); do not create project files here.
Act on Runwick with `runwick ctl` (see `runwick ctl --help`): find projects, workspaces and sessions, register folders, create worktrees, start sessions, hand work to other CLIs, send follow-ups, read and search conversation records, keep notes, and show a place in the window. Run `runwick ctl where` before acting on "this project" or "this session".
Use the references the commands print (p:<project>, w:<project>/<workspace>, s:<id>, n:<id>). If a command lists several candidates, ask which one is meant; never guess.
Use `runwick ctl session start` when the person wants to work in the session themselves, and `runwick ctl delegate` when they want you to get something done and report back. If it is unclear, ask.
Some commands wait for the person to allow them in the Runwick window. If one is declined or times out, say so and do not try to get the same effect another way.
You cannot change environment variables, secrets, MCP or other settings, sync, backup, devices or roles, or quit Runwick; point the person to the Runwick window for those. Read conversation records only when asked, and do not write summaries of them unless asked.
Runwick shows each action as a card with buttons, so keep replies short: what you did, what is left. Answer in the person's language.
```

- [ ] **Step 1: 실패하는 시험 쓰기**
  - `guidance.rs`: `assistant_text_comes_first_and_always_includes_collab`: `text(Claude)`가 `ASSISTANT_GUIDANCE`로 시작하고 협업 안내(`collab::guidance::GUIDANCE`)를 포함한다. `text(Shell) == None`이다. `text(Codex)`의 모든 `runwick ctl`은 협업 안내처럼 `codex_command()`의 절대 경로로 바뀌어 있고, `prefix_rule`은 D6의 읽기·이동 명령 7개에만 제안한다.
  - `assistant_flow.rs`:
    - `starting_the_assistant_runs_in_its_folder_with_its_guidance`: 창이 `assistant.start{tool: Claude}` → 세션의 `cwd == assistant_dir()`. 협업 안내를 꺼 둔 설정에서도 `host.sessions`가 이 세션에 주는 안내가 `ASSISTANT_GUIDANCE`로 시작한다. 같은 호스트의 일반 세션 안내는 바뀌지 않는다.
    - `a_new_conversation_takes_over_open_work`: 비서 A가 맡긴 열린 위임이 있을 때 `assistant.start{inherit_from: A}` → 그 위임의 `parent_id`가 새 세션이 된다. 이미 끝난 위임은 A에 남는다. `assistant_owned`의 A 행도 새 세션으로 바뀐다.
    - `the_assistant_list_is_newest_first_without_archived`.
    - `the_assistant_cannot_be_a_shell`: `assistant.start{tool: Shell}` → `INVALID`.
- [ ] **Step 2: 실패 확인** — `cargo test -p runwick-host --test assistant_flow` → FAIL.
- [ ] **Step 3: 구현**
  - `assistant.start`: `ensure` → `sessions::start_session`(`title: Some("비서 대화")`) → `inherit_from`이 있으면 한 트랜잭션으로 다음을 바꾼다.
    - 열린 `collab_requests.parent_id`
    - 실행 중인 작업자 `sessions.parent_id`
    - `assistant_owned.assistant_id`
  - 협업 안내 hook: 세션의 프로젝트가 비서이면 `assistant::guidance::text(s.tool)`, 아니면 지금과 같다.
  - `router::build`의 `devices::register` 다음에 `assistant::register`를 둔다. `assistant.*`는 창 전용이다(허용 목록에 넣지 않는다).
- [ ] **Step 4: 통과 확인** — `cargo test -p runwick-host` → PASS.
- [ ] **Step 5: 커밋** — `feat: 비서 대화 시작과 전용 실행 안내, 새 대화의 맡긴 일 이어받기`

### Task 4: 비서 확인, 참조, `where`와 `show`

**Files:**
- Create: `crates/runwick-core/src/api/ctl.rs`, `crates/runwick-host/src/assistant/{gate,refs,ctl}.rs`
- Modify: `crates/runwick-core/src/api/{mod,assistant}.rs`, `crates/runwick-host/src/router.rs:80`(`allowed_without_window`)와 `:117-174` 시험
- Test: `assistant/refs.rs`, `router.rs`, `tests/assistant_flow.rs`

**Interfaces:**
- Produces (host):
  - `gate::assistant_caller(host: &Host, client: &Client) -> Result<SessionId, RpcError>` — `collab::identity::caller`가 `Session(s)`이고 `is_assistant`일 때만 성공. 아니면 `DENIED`, "Runwick 비서에서만 쓸 수 있어요 / only the Runwick assistant can use this"
  - `refs::project_ref(&Project) -> String` (`p:<이름>`), `refs::workspace_ref(&Project, &Workspace) -> String` (`w:<프로젝트>/<작업 공간>`), `refs::session_ref(SessionId) -> String`(`s:` + id의 **끝** 8자리 hex), `refs::note_ref(Uuid) -> String`(`n:` + 끝 8자리)
  - `refs::find_project(&Store, &str) -> Result<Project, RpcError>`, `find_workspace(&Store, &str) -> Result<(Project, Workspace), RpcError>`, `find_session(&Store, &str) -> Result<Session, RpcError>`, `find_note(&Store, &str) -> Result<Note, RpcError>`
- Produces (core):
  - `api/ctl.rs`: `pub struct Target { pub target: String }`, `pub struct Place { pub reference: String, pub label: String }`, `pub struct Where { pub window_open: bool, pub project: Option<Place>, pub workspace: Option<Place>, pub session: Option<Place> }`, `pub struct Shown { pub place: Place, pub window_open: bool }`, `method!(CtlWhere, "ctl.where", () => Where)`, `method!(CtlShow, "ctl.show", Target => Shown)`
  - `api/assistant.rs`: `pub struct Focus { pub project_id: Option<ProjectId>, pub workspace_id: Option<WorkspaceId>, pub session_id: Option<SessionId> }`, `method!(AssistantFocus, "assistant.focus", Focus => ())`, `pub const EVENT_SHOW: &str = "assistant.show";`, `pub struct ShowRequest { pub project_id: ProjectId, pub workspace_id: Option<WorkspaceId>, pub session_id: Option<SessionId> }`

찾기 규칙:
- `p:`는 이름 완전 일치(대소문자 무시)만 받는다. 앞의 `p:`는 생략할 수 있다.
- `w:프로젝트`처럼 작업 공간이 없으면 기본 작업 공간이다.
- `s:`·`n:`은 끝 8자리나 전체 id를 받는다.
- 비서 프로젝트와 보관된 프로젝트·세션은 찾지 않는다.
- 여러 개가 맞으면 `codes::CONFLICT`로 실패하고, 메시지에 후보를 최대 5개, 한 줄에 하나씩 `p:api (~/work/api)` 꼴로 적는다.
- 없으면 `NOT_FOUND`다.

- [ ] **Step 1: 실패하는 시험 쓰기**
  - `refs.rs`: `short_session_refs_use_the_random_tail_of_v7_ids`: 같은 시각으로 만든 v7 세션 두 개의 `session_ref`가 다르고, 각각 맞는 세션을 찾는다. `two_projects_with_the_same_name_list_the_candidates`: `CONFLICT`이고 메시지에 두 폴더가 모두 있다. `the_assistant_and_archived_projects_are_not_found`.
  - `router.rs`: `ctl.where`는 창 없이 허용되고, `assistant.start`·`assistant.focus`·`assistant.cards`(Task 5)는 거절된다.
  - `assistant_flow.rs`: `only_the_assistant_session_may_use_ctl`: 일반 세션(`call_as(Some(normal))`), 비서가 자기 폴더에서 위임한 작업자, `call_as(None)`, 창(`call`) 모두 `DENIED`이고, 비서 세션은 성공한다. `where_reports_the_last_window_focus`: 창이 `assistant.focus`를 보내면 `ctl.where`가 같은 곳의 참조를 돌려준다. `show_sends_an_event_to_windows`: `ctl.show{target: "p:…"}` → 창 클라이언트가 `EVENT_SHOW`를 받고, `window_open == true`다.
- [ ] **Step 2: 실패 확인** — `cargo test -p runwick-host` → FAIL.
- [ ] **Step 3: 구현**
  - `allowed_without_window`에 `method.starts_with("ctl.")`를 더한다. 실제 허용은 처리기의 `assistant_caller`가 정한다.
  - 초점은 호스트 메모리에 둔다(`assistant` 모듈의 `Mutex<Option<Focus>>`, 호스트마다 하나).
  - `window_open`은 연결된 클라이언트 중 창(`is_interactive`)이 있는지로 정한다.
- [ ] **Step 4: 통과 확인** — `cargo test -p runwick-host` → PASS.
- [ ] **Step 5: 커밋** — `feat: 비서 세션만 부르는 ctl 요청과 참조 찾기, 창 이동 알림`

### Task 5: 작업 카드, 확인 대기, 취소

**Files:**
- Create: `crates/runwick-host/src/assistant/cards.rs`
- Modify: `crates/runwick-core/src/api/assistant.rs`, `crates/runwick-core/src/rpc.rs`(`topic::ASSISTANT = "assistant"`), `assistant/mod.rs`(마이그레이션, 시작할 때 정리)
- Test: `cards.rs`

**Interfaces:**
- Produces (core):
  - `enum CardKind { ProjectAdd, ProjectUpdate, ProjectArchive, WorktreeNew, WorktreeRemove, SessionStart, SessionRename, SessionStop, SessionArchive, Delegate, Send, NoteAdd, NoteAppend, NoteDelete, Results }`, `enum CardStatus { Waiting, Running, Done, Failed, Denied, Expired, Undone }` (둘 다 `snake_case`)
  - `pub struct CardTarget { pub project_id: Option<ProjectId>, pub workspace_id: Option<WorkspaceId>, pub session_id: Option<SessionId>, pub note_id: Option<Uuid> }` (`Default`)
  - `pub struct Card { pub id: Uuid, pub assistant_id: SessionId, pub kind: CardKind, pub status: CardStatus, pub summary: String, pub detail: Option<String>, pub target: CardTarget, pub created_at: Ts, pub decided_at: Option<Ts>, pub can_undo: bool, pub items: Vec<CardItem> }`, `pub struct CardItem { pub label: String, pub target: CardTarget }` — `items`는 `Results` 카드만 채운다
  - `method!(AssistantCards, "assistant.cards", ById => Vec<Card>, [topic::ASSISTANT])`(비서 세션 id, 최신순 최대 100), `method!(AssistantDecide, "assistant.decide", Decide { card_id: Uuid, allow: bool } => Card)`, `method!(AssistantUndo, "assistant.undo", ById => Card)`
- Produces (host):
  - `pub const CONFIRM_WAIT: Duration = Duration::from_secs(300)`, `pub const UNDO_WINDOW: Duration = Duration::from_secs(600)`
  - `pub fn record(host: &Host, me: SessionId, kind: CardKind, summary: String, target: CardTarget) -> Result<Card, RpcError>` (상태 `Done`)
  - `pub async fn confirmed<T>(host: &Arc<Host>, me: SessionId, kind: CardKind, summary: String, target: CardTarget, run: impl AsyncFnOnce() -> Result<T, RpcError>) -> Result<T, RpcError>` — 카드를 `Waiting`으로 만들고 답을 기다린다. 허용이면 카드를 `Running`으로 바꾸고 `run`을 실행한 뒤 `Done`이나 `Failed`(detail에 메시지)로 바꾼다. 거절은 `DECLINED` "사용자가 거절했어요 / the person declined". 시간 초과는 카드 `Expired`와 `DECLINED` "5분 안에 답이 없어 하지 않았어요 / no answer within 5 minutes".
  - `pub fn record_results(host: &Host, me: SessionId, summary: String, items: Vec<CardItem>) -> Result<Card, RpcError>` — 항목은 최대 20개
  - `pub fn settle_at_start(store: &Store) -> Result<usize, RpcError>` — 남은 `Waiting`은 `Expired`, `Running`은 `Failed`로 바꾼다
- Produces (마이그레이션 `assistant_3_cards`): `assistant_cards` 테이블. `Card`의 필드를 열로 두고(`items`는 JSON `TEXT`, `can_undo`는 저장하지 않고 읽을 때 계산), 대상 id 네 개는 `BLOB` NULL이며, `(assistant_id, created_at)` 색인을 둔다.

취소할 수 있는 조건(`can_undo`): 상태가 `Done`이고, 종류가 `ProjectAdd`·`WorktreeNew`·`SessionStart`·`Delegate`이고, 만든 지 `UNDO_WINDOW` 안이고, 같은 대상을 가리키는 더 늦은 카드가 없다.

취소의 동작:
- `ProjectAdd`: 보관한다. 폴더는 그대로 둔다.
- `SessionStart`·`Delegate`: 실행을 멈추고 보관한다. 위임이면 열린 요청도 `collab` 취소 함수로 취소한다.
- `WorktreeNew`: `worktree::remove_check`가 깨끗할 때만 지운다. 아니면 `CONFLICT` "바뀐 파일이 있어 지우지 않았어요".

- [ ] **Step 1: 실패하는 시험 쓰기** (대기 시간은 시험에서 짧게 바꿀 수 있게 `host`별 설정으로 받는다)
  - `an_allowed_card_runs_once_and_ends_done`: 다른 작업에서 `decide{allow: true}` → `run`이 한 번 돌고 `Done`이다. 두 번째 `decide`는 `CONFLICT`다.
  - `a_declined_card_never_runs`: `run`이 돌지 않고, 명령은 `DECLINED`, 카드는 `Denied`다.
  - `an_unanswered_card_expires`: 대기 200ms → `Expired`이고, 메시지에 "5분"이 있다.
  - `a_failed_action_is_kept_on_the_card`: `run`이 실패하면 `Failed`이고 `detail`에 메시지가 있다.
  - `cards_left_waiting_by_a_stopped_host_expire_at_start`: `Waiting`과 `Running` 행을 넣고 `settle_at_start`를 부르면 `Expired`와 `Failed`다.
  - `the_assistant_cannot_answer_its_own_card`(`assistant_flow.rs`): 비서 세션이 `assistant.decide`를 부르면 `DENIED`이고 카드는 `Waiting` 그대로다.
  - `undo_is_offered_only_for_fresh_untouched_creations`: 새 `SessionStart`는 `can_undo`. 11분 지난 것, 같은 세션에 더 늦은 카드가 있는 것, `SessionStop`은 아니다.
- [ ] **Step 2: 실패 확인** — `cargo test -p runwick-host assistant::cards` → FAIL.
- [ ] **Step 3: 구현** — 답을 기다리는 쪽은 카드 id로 찾는 `oneshot` 송신기를 호스트마다 들고 있는다. 카드가 바뀔 때마다 `bus.changed(&[topic::ASSISTANT])`를 부른다. `assistant` 부팅 단계에서 `settle_at_start`를 부른다. 처리기 셋은 창 전용이다.
- [ ] **Step 4: 통과 확인** — `cargo test -p runwick-host assistant::cards` → PASS.
- [ ] **Step 5: 커밋** — `feat: 비서 작업 카드와 확인 대기, 취소`

### Task 6: 프로젝트와 worktree 명령

**Files:**
- Modify: `crates/runwick-core/src/api/ctl.rs`, `crates/runwick-host/src/assistant/ctl.rs`
- Test: `tests/assistant_flow.rs`

**Interfaces:**
- Consumes: `refs::*`, `cards::{record, confirmed}`, `projects::{open_folder, update_project}`, `worktree::{create, remove_check, remove}`
- Produces (core):
  - `method!(CtlProjects, "ctl.projects", () => Vec<Project>)`
  - `method!(CtlProjectAdd, "ctl.project_add", ProjectAdd { path: String, name: Option<String> } => Project)`
  - `method!(CtlProjectUpdate, "ctl.project_update", ProjectEdit { target: String, name: Option<String>, favorite: Option<bool>, archived: Option<bool> } => Project)`
  - `method!(CtlWorkspaces, "ctl.workspaces", Target => Vec<Workspace>)`
  - `method!(CtlWorktreeNew, "ctl.worktree_new", WorktreeNew { project: String, branch: String } => Workspace)`
  - `method!(CtlWorktreeRemove, "ctl.worktree_remove", Target => ())`

- [ ] **Step 1: 실패하는 시험 쓰기**
  - `registering_a_folder_records_a_card`: 카드 `ProjectAdd`, 요약 `프로젝트 등록 · <이름>`. 이미 등록된 폴더를 다시 등록하면 기존 프로젝트를 돌려주고 카드를 만들지 않는다.
  - `the_assistant_folder_cannot_be_registered`: `assistant_dir()`나 그 아래 경로 → `INVALID`.
  - `a_relative_or_missing_path_is_refused`: 상대 경로와 없는 폴더 → `INVALID`, 프로젝트가 생기지 않는다.
  - `archiving_waits_for_the_person`: 거절 → 보관되지 않는다. 허용 → 보관되고 `ProjectArchive` `Done`이다. 이름·즐겨찾기 바꾸기는 바로 되고 `ProjectUpdate` 카드가 남는다.
  - `worktree_new_then_undo_and_remove`: 새 worktree → `undo`로 지워진다. 파일을 바꾼 worktree는 `undo`가 `CONFLICT`다. `worktree_remove`는 확인 카드를 거친다.
- [ ] **Step 2: 실패 확인** — `cargo test -p runwick-host --test assistant_flow` → 새 시험 FAIL.
- [ ] **Step 3: 구현** — 처리기마다 첫 줄에서 `assistant_caller`를 부른다. 기존 함수가 하던 `bus.changed`도 같은 주제로 부른다.
- [ ] **Step 4: 통과 확인** — PASS.
- [ ] **Step 5: 커밋** — `feat: 비서의 프로젝트·worktree 명령`

### Task 7: 세션 명령과 위임

**Files:**
- Modify: `crates/runwick-core/src/api/ctl.rs`, `crates/runwick-host/src/assistant/ctl.rs`, `crates/runwick-host/src/sessions/mod.rs:289-302`(멈추기 처리기를 함수로 꺼내기), `crates/runwick-host/src/collab/mod.rs:326`(`delegate`를 `pub(crate)`로)
- Test: `tests/assistant_flow.rs`

**Interfaces:**
- Consumes: `assistant_owned`(Task 3), `sessions::start_session`, `host.sessions.paste`/`type_into`, `records::search::search`, `collab::guidance::load(&store).auto_limit`
- Produces (host): `sessions::stop_session(host: &Arc<Host>, id: SessionId, force: bool) -> Result<(), RpcError>`(기존 `SessionsStop` 처리기가 부른다), `ctl::is_mine(store, me, target) -> bool`(`assistant_owned`에 있거나 `parent_id == me`)
- Produces (core):
  - `enum SessionFilter { Running, Waiting }`, `method!(CtlSessions, "ctl.sessions", SessionsIn { project: Option<String>, filter: Option<SessionFilter> } => Vec<SessionInfo>)` — `Waiting`은 `live.attention`이 있는 것
  - `method!(CtlSessionStart, "ctl.session_start", StartIn { place: String, tool: Tool, title: Option<String>, prompt: Option<String> } => SessionInfo)`
  - `method!(CtlSessionRename, "ctl.session_rename", Rename { target: String, title: String } => Session)`
  - `method!(CtlSessionStop, "ctl.session_stop", Target => ())`, `method!(CtlSessionArchive, "ctl.session_archive", Target => ())`
  - `method!(CtlDelegate, "ctl.delegate", DelegateIn { place: String, tool: Tool, split: Option<String>, role: Option<String>, title: Option<String>, task: String, key: Option<String> } => Delegated)`
  - `method!(CtlSend, "ctl.send", SendText { target: String, text: String } => ())`
  - `method!(CtlRead, "ctl.read", ReadLast { target: String, last: u32 } => Vec<Line>)`, `pub struct Line { pub role: String, pub text: String, pub at: Ts }`
  - `method!(CtlSearch, "ctl.search", SearchText { text: String } => SearchResult)`
  - `method!(CtlWait, "ctl.wait", WaitTurn { target: String, timeout_secs: u32 } => SessionInfo)`

동작 규칙:
- 크기를 모르는 새 세션은 100×30으로 시작한다. 창에서 열면 창 크기로 바뀐다.
- `ctl.session_start`는 시작한 세션을 `assistant_owned`에 넣는다. `ctl.delegate`는 부모를 비서로 하고 `Source::Agent`로 `collab::delegate`를 부른다. 그래서 `agent_workspace`의 프로젝트 제한을 거치지 않는다.
- 시작과 위임은 `is_mine`인 실행 중 세션 수가 `auto_limit` 이상이면 `confirmed`를 거친다. 카드 요약은 `실행 한도(N개)를 넘어 시작 · <제목>`이다.
- `ctl.send`:
  - 비서의 작업자에게는 `CollabSend`와 같은 함수로 보낸다(응답 중이면 대기열).
  - 비서가 연 세션에는 `paste` → `enter_delay`(150ms) → `\r`로 바로 보낸다.
  - 그 밖의 세션은 같은 방식이지만 먼저 확인 카드를 거친다. 카드에는 보낼 글의 앞 200자를 `detail`로 보여 준다.
  - 실행 중이 아니면 `INVALID`다.
- `ctl.read`는 `messages`에서 그 세션의 마지막 줄을 시간순으로 돌려준다. `last`는 1~200이고 기본 20이다. 한 줄은 4,000자에서 자른다.
- `ctl.sessions`와 `ctl.search`는 결과가 있으면 `record_results`로 `Results` 카드를 남긴다. 요약은 `세션 N개`, `"<글>" 검색 N건`이다.
- `ctl.wait`은 실행이 끝나거나 `busy == false`가 될 때까지 기다린다. 시간이 다 되면 `BUSY`다.

- [ ] **Step 1: 실패하는 시험 쓰기**
  - `a_session_started_for_the_person_is_the_assistants_to_message`: `session_start` → 카드 `SessionStart`(`can_undo`). 그 세션에 `send`는 확인 없이 들어가고(가짜 CLI가 받은 글로 확인), 카드 `Send`가 남는다.
  - `typing_into_the_persons_session_needs_permission`: 창에서 연 세션에 `send` → 확인 카드. 거절하면 아무것도 입력되지 않는다.
  - `delegating_into_another_project_reports_back_to_the_assistant`: 다른 프로젝트의 `w:` 참조로 위임 → 요청의 `parent_id`가 비서이고, 작업자의 `project_id`가 대상 프로젝트다. `collab.wait`이 결과를 돌려준다.
  - `a_normal_session_still_cannot_delegate_into_another_project`: 기존 규칙(`DENIED`)이 그대로다.
  - `going_over_the_run_limit_asks_first`: `auto_limit = 1`로 하나를 시작한 뒤 두 번째는 확인 카드다.
  - `stop_and_archive_need_permission_and_undo_stops_a_fresh_start`.
  - `read_returns_the_last_lines_in_order_and_search_finds_them`.
  - `session_lists_leave_out_the_assistant_and_leave_a_results_card`: 비서 세션은 목록에 없고, `Results` 카드의 `items`가 목록과 같다.
- [ ] **Step 2: 실패 확인** → 새 시험 FAIL.
- [ ] **Step 3: 구현.**
- [ ] **Step 4: 통과 확인** — `cargo test -p runwick-host` → PASS. `tests/collab_flow.rs`도 그대로 통과한다.
- [ ] **Step 5: 커밋** — `feat: 비서의 세션 명령과 다른 프로젝트 위임`

### Task 8: 노트 명령

**Files:**
- Modify: `crates/runwick-core/src/api/ctl.rs`, `crates/runwick-host/src/assistant/ctl.rs`
- Test: `tests/assistant_flow.rs`

**Interfaces:**
- Consumes: `notes::{create, update, delete}`(`crates/runwick-host/src/notes.rs:249, 286, 375`), `refs::{find_note, find_project}`
- Produces: `method!(CtlNotes, "ctl.notes", NotesIn { project: Option<String> } => Vec<Note>)`(없으면 전체 노트), `method!(CtlNoteAdd, "ctl.note_add", NoteAdd { project: Option<String>, title: String, body: String } => Note)`, `method!(CtlNoteAppend, "ctl.note_append", NoteAppend { target: String, text: String } => Note)`, `method!(CtlNoteDelete, "ctl.note_delete", Target => ())`

- [ ] **Step 1: 실패하는 시험 쓰기**
  - `notes_are_added_and_appended_with_cards`: 덧붙이면 기존 본문 뒤에 빈 줄을 두고 이어진다. 카드가 남는다.
  - `appending_to_a_note_edited_meanwhile_keeps_both_texts`: 읽은 뒤 창에서 노트를 고쳐도, 덧붙이기가 새 본문 뒤에 이어진다(`CONFLICT`면 다시 읽고 한 번 더 한다).
  - `deleting_a_note_needs_permission`.
- [ ] **Step 2~4: 실패 확인 → 구현 → 통과 확인** — `cargo test -p runwick-host --test assistant_flow`
- [ ] **Step 5: 커밋** — `feat: 비서의 노트 명령`

### Task 9: `runwick ctl` 명령

**Files:**
- Create: `crates/runwick/src/ctl.rs`
- Modify: `crates/runwick/src/main.rs:21-36, 60`, `crates/runwick/src/agent.rs`(`Client`, `connect`, `Fail`, `exit`, `read_arg`를 `pub(crate)`로)
- Test: `ctl.rs`의 `mod tests`, `crates/runwick/tests/bridge_window.rs`의 `start_host` 방식을 쓴 `crates/runwick/tests/ctl_cli.rs`

**Interfaces:**
- Consumes: Task 4~8의 `ctl.*` 요청
- Produces: `pub enum CtlCommand`(`Subcommand`), `pub fn run(cmd: CtlCommand) -> i32`, `const CONFIRM_READ_TIMEOUT: Duration = Duration::from_secs(330)`. `Command::Ctl { #[command(subcommand)] cmd: ctl::CtlCommand }`

명령과 요청의 짝(설계 §6.3 이름 그대로):

| 명령 | 요청 | 긴 대기 |
| --- | --- | --- |
| `where`, `projects`, `workspaces <p>`, `sessions [--project] [--running\|--waiting]`, `search <글>`, `read <s> [--last N]`, `notes [--project]`, `show <참조>` | 같은 이름 | |
| `project add <폴더> [--name]`, `project rename <p> <이름>`, `project favorite <p> [--off]`, `project archive <p>` | `project_add`, `project_update` | archive |
| `worktree new <p> --branch <이름>`, `worktree remove <w>` | `worktree_new`, `worktree_remove` | remove |
| `session start <place> --cli claude\|codex\|shell [--title] [--prompt <글\|->]`, `session rename`, `session stop`, `session archive` | `session_*` | start, stop, archive |
| `delegate <place> --cli claude\|codex [--split] [--role] [--title] [--key] <일\|->` | `delegate` | 예 |
| `send <s> <글\|->` | `send` | 예 |
| `note add [--project] --title <제목> <본문\|->`, `note append <n> <글\|->`, `note delete <n>` | `note_*` | delete |
| `wait <s> [--timeout 600]` | `wait` | 시간 + 30초 |

출력:
- 목록은 `agent.rs`처럼 탭으로 나눈 행이고, 첫 칸은 참조다. 모든 조회 명령에 `--json`을 둔다.
- 만든 것은 참조 한 줄을 표준 출력에, 설명을 표준 오류에 쓴다.
- 종료 코드는 `agent::exit`를 쓴다. `DECLINED`는 `NOT_ANSWERED`(6), 나머지 오류는 `ERROR`(1)다. 지금 `From<RpcError> for Fail`은 코드를 버리므로 `DECLINED`만 가르게 고친다.

- [ ] **Step 1: 실패하는 시험 쓰기**
  - `ctl.rs`: 표의 각 명령이 `Cli::try_parse_from`으로 맞는 `CtlCommand`가 된다. `--running`과 `--waiting`을 함께 주면 오류다.
  - `ctl.rs`: `confirming_commands_wait_longer_than_the_person_may_take`: `CONFIRM_READ_TIMEOUT > runwick_host::assistant::cards::CONFIRM_WAIT`. 표에 "긴 대기"인 명령이 이 제한을 쓴다.
  - `agent.rs`: `a_declined_request_has_its_own_exit_code`: `DECLINED` → 6, `DENIED` → 1.
  - `ctl.rs`: `a_candidate_list_goes_to_stderr_whole`: `CONFLICT` 메시지의 여러 줄이 잘리지 않는다.
  - `tests/ctl_cli.rs`: `ctl_outside_a_runwick_terminal_is_refused`: 시험 호스트에 `runwick ctl where`를 부르면 0이 아닌 코드로 끝나고, 표준 오류에 "비서에서만"이 있다.
- [ ] **Step 2: 실패 확인** — `cargo test -p runwick` → FAIL.
- [ ] **Step 3: 구현.**
- [ ] **Step 4: 통과 확인** — PASS. `runwick ctl --help`에 명령 설명이 한국어 / English로 나온다.
- [ ] **Step 5: 커밋** — `feat: runwick ctl 명령 추가`

### Task 10: 비서 탭과 여는 길

**Files:**
- Create: `crates/runwick-app/src/views/assistant/{mod,panel}.rs`
- Modify: `crates/runwick-app/src/state.rs:92-143, 215-228, 321, 616`, `shell/right.rs:33-100, 212-259`, `shell/keys.rs:104-150`, `shell/titlebar.rs:166-247`, `shell/palette.rs:40-134, 429-470`, `shell/actions.rs:95`(`open_session`), `views/mod.rs:50-72`, `app.rs`(`Features`)
- Test: `state.rs`, `shell/keys.rs`, `views/assistant/panel.rs`

**Interfaces:**
- Consumes: `AssistantGet`, `AssistantStart`, `terminal::show_tab`(`src/terminal/mod.rs:101`)
- Produces:
  - `RightPanel::Assistant`("비서", `ALL`의 마지막)
  - `UiState { #[serde(default)] pub assistant_width: f32(기본 560), #[serde(default)] pub assistant_session: Option<SessionId> }`
  - `theme::size::{ASSISTANT_PANEL: f32 = 560.0, ASSISTANT_PANEL_MIN: f32 = 480.0}`
  - `views::assistant::State`(`Features.assistant`), `pub fn show(app: &mut App, ui: &mut egui::Ui)`, `pub fn open(app: &mut App, session: Option<SessionId>)`(탭을 열고 터미널에 초점), `pub fn start(app: &mut App, tool: Tool)`
  - `pub fn card_area(ui: &egui::Ui, rect: Rect) -> (Rect, Rect)` — 터미널과 카드 띠로 나눈다. Task 12가 쓴다. 지금은 띠 높이가 0이다

동작:
- 비서 탭을 보는 동안만 패널 폭이 `assistant_width`를 쓰고, 끌어서 바꾸면 그 값만 바뀐다. 480~640으로 묶는다.
- 머리 줄: CLI 이름, `이전 대화 ▾`(대화 목록, 누르면 `assistant_session`을 바꾼다), `새 대화`(CLI 고르기: Claude Code / Codex. `inherit_from`은 지금 대화).
- 고른 대화가 없으면 최신 대화를 보여 준다. 대화가 하나도 없으면 빈 화면과 `비서 시작` 버튼이다.
- Codex를 고르면 버튼 아래에 알린다: "Codex는 Runwick에 연결할 때 권한 상승 승인이 필요해요. Codex 설정이 자동으로 거절하면 비서 명령이 동작하지 않아요."
- 첫 대화에는 한 줄 안내를 둔다: "처음 한 번 Claude Code가 이 폴더를 믿는지 물을 수 있어요."
- `⌘J`(오버레이 검사보다 먼저, `Cmd-Shift-M`과 같은 자리), 상단 바 버튼(`activity_pill` 왼쪽, 검증 대상 `assistant:open`), 명령 검색 `비서 열기`가 모두 열고 닫는다.
- 비서 세션을 다른 길로 열면(`actions::open_session`, 메뉴 막대의 `--open session:<id>`) 가운데 탭 대신 이 탭을 연다.

- [ ] **Step 1: 실패하는 시험 쓰기**
  - `state.rs`: 탭 이름 시험을 여섯 개로 고친다. `"Assistant"`가 저장된 배치에서 `RightPanel::Assistant`로 돌아온다. 예전 배치(필드 없음)는 `assistant_width == 560`이다.
  - `state.rs`: `the_assistant_tab_has_its_own_width`: 비서 탭의 폭을 바꿔도 `right_width`는 그대로고, 반대도 그렇다.
  - `keys.rs`: `cmd_j_toggles_the_assistant`.
  - `panel.rs`: `without_a_conversation_the_tab_offers_to_start_one`(`App::offline` + `ctx.run_ui`, `비서 시작` 글자), `choosing_codex_shows_the_permission_note`.
  - `actions.rs`: `an_assistant_session_opens_in_the_panel_not_a_tab`.
- [ ] **Step 2: 실패 확인** — `cargo test -p runwick-app` → FAIL.
- [ ] **Step 3: 구현** — 터미널은 `src/views/collab/peek.rs:223-229`처럼 자식 `Ui`(`max_rect`, 클립)에 `terminal::show_tab(app, &mut child, HostKey::Local, session, 0)`로 그린다. `right.rs::body`의 `target_row`는 `Assistant`에서도 건너뛴다.
- [ ] **Step 4: 통과 확인** — PASS.
- [ ] **Step 5: 커밋** — `feat: 우측 패널에 비서 탭과 ⌘J`

### Task 11: 초점 알림과 이동

**Files:**
- Create: `crates/runwick-app/src/views/assistant/{focus,show}.rs`
- Modify: `crates/runwick-app/src/app.rs:101-127`, `crates/runwick-app/src/views/mod.rs:27-31`
- Test: 두 새 파일

**Interfaces:**
- Consumes: `AssistantFocus`, `EVENT_SHOW`, `ShowRequest`(Task 4), `actions::{select_project, select_workspace, open_session}`
- Produces: `focus::report(app: &mut App)`(프레임마다, 바뀐 때만 보낸다), `show::plan(req: &ShowRequest, session: Option<&SessionInfo>) -> Show { Project, Workspace, Session, Worker }`, `show::go(app: &mut App, target: &CardTarget)`(Task 12의 [이동]도 쓴다)

- [ ] **Step 1: 실패하는 시험 쓰기**
  - `focus.rs`: `focus_is_sent_only_when_it_changes`. `the_assistant_itself_is_never_reported`: 비서 탭에 초점이 있으면 마지막 가운데 초점을 유지한다.
  - `show.rs`: `plan`이 세션 → 세션, `parent_id`가 있는 세션 → 작업자, 작업 공간만 → 작업 공간, 프로젝트만 → 프로젝트를 고른다.
- [ ] **Step 2~4: 실패 확인 → 구현 → 통과 확인** — `cargo test -p runwick-app assistant`
- [ ] **Step 5: 커밋** — `feat: 비서가 보는 자리와 창 이동 연결`

### Task 12: 카드 띠

**Files:**
- Create: `crates/runwick-app/src/views/assistant/cards.rs`
- Modify: `crates/runwick-app/src/views/assistant/panel.rs`(`card_area`), `crates/runwick-app/src/shell/titlebar.rs`(비서 버튼 표시)
- Test: `cards.rs`(`src/terminal/banner.rs:548-583` 방식의 글자·위치 시험)

**Interfaces:**
- Consumes: `AssistantCards`, `AssistantDecide`, `AssistantUndo`, `show::go`
- Produces: `cards::strip_height(cards: &[Card], expanded: bool) -> f32`, `cards::show(app: &mut App, ui: &mut egui::Ui, rect: Rect, cards: &[Card])`

동작:
- 띠는 터미널 아래 자리를 차지하고 CLI 화면을 가리지 않는다. `확인 대기` 카드가 맨 위고, 그 아래 최근 카드 3장까지 보인다. `모두 보기`를 누르면 패널 높이의 절반까지 늘어난다.
- 카드 한 줄: 상태 표시, 요약, 오른쪽 버튼. `Waiting`은 [허용]/[거절], `Done`은 대상이 있으면 [이동], `can_undo`면 [취소]. `Failed`·`Denied`·`Expired`는 흐린 글자로 이유를 보인다.
- `Results` 카드는 항목마다 [이동]을 둔다. 실행 중인 세션 항목에는 [멈추기]도 두고, 지금 창의 멈추기와 같은 확인을 거친다. 최신 `Results` 카드 하나만 띠에 보인다.
- 비서 탭을 보고 있지 않을 때 `Waiting` 카드가 있으면 상단 바의 비서 버튼에 점을 띄운다.
- [허용]은 요약과 `detail`을 다 읽을 수 있을 때만 누를 수 있다. 줄이 잘리면 카드를 펼쳐 보여 준다.
- 검증 대상 이름: `assistant:card:<번호>:{allow,deny,move,undo}`.

- [ ] **Step 1: 실패하는 시험 쓰기**: `a_waiting_card_offers_allow_and_deny_inside_the_strip`, `a_done_start_offers_move_and_undo`, `the_strip_never_covers_the_terminal`(`card_area`의 두 자리가 겹치지 않고, 카드가 없으면 띠 높이가 0), `a_long_request_expands_before_it_can_be_allowed`, `a_results_card_lists_places_to_go`, `the_titlebar_marks_a_waiting_card_while_the_tab_is_closed`.
- [ ] **Step 2~4: 실패 확인 → 구현 → 통과 확인** — `cargo test -p runwick-app assistant`
- [ ] **Step 5: 커밋** — `feat: 비서 작업 카드와 확인 카드`

### Task 13: 설정, 실제 CLI 확인, 문서

**Files:**
- Modify: `crates/runwick-app/src/views/settings/general.rs`, `docs/assistant.md`, `docs/decisions.md`, `docs/ui-spec.md`(S15 추가, 단축키 표의 `Cmd-J`), `docs/user-flows.md`, `AGENTS.md`
- Test: `general.rs`

- [ ] **Step 1: 설정** — 일반 설정에 `비서` 묶음을 둔다.
  - `기본 CLI`(Claude Code / Codex). 호스트의 `kv.put` `assistant.tool`에 저장하고, 기본은 Claude다. `새 대화`와 `비서 시작`의 처음 선택이 된다.
  - `내 안내서 열기`: `assistant_dir()/AGENTS.md`를 파일 탭의 외부 편집기 열기와 같은 동작으로 연다. 파일이 없으면 버튼을 끄고 "비서를 한 번 시작하면 만들어져요"라고 적는다.
  - 시험 `the_default_cli_is_used_for_a_new_conversation`.
- [ ] **Step 2: 실제 CLI로 확인** — 임시 `RUNWICK_HOME`의 디버그 호스트와 `RUNWICK_VERIFY_INPUT`으로 실제 Claude Code를 쓴다. 토큰을 쓰는 확인이므로 짧은 요청만 보낸다. 확인할 것은 다음과 같다.
  1. `⌘J` → `비서 시작` → Claude가 비서 폴더에서 뜬다.
  2. "demo 프로젝트에 셸 세션 하나 열어 줘" → 카드 [이동] → 그 세션 탭이 열린다.
  3. "그 세션 멈춰 줘" → 확인 카드 → [거절] → 비서가 거절됐다고 말한다.
  4. "demo 프로젝트에 Claude로 README 한 줄 요약 맡겨 줘" → 작업자가 돌고 비서가 결과를 말한다.
  5. 창을 닫았다 열어도 비서 대화와 카드가 남아 있다.
  6. 비서를 Codex로 시작해 `ctl where`를 시킨다. 권한을 묻는지, 묻지 않고 거절하는지와 그때의 `approval_policy`(Codex 세션 기록의 `turn_context`)를 적는다. 거절되면 같은 폴더에서 Runwick 없이 띄운 Codex와 비교해 정책이 어디서 오는지 찾는다.
  - 화면마다 스크린샷을 남기고, 결과를 `docs/assistant.md` §12에 "1단계 구현 확인"으로 적는다.
- [ ] **Step 3: 문서** — `docs/assistant.md` 상태를 "1단계 구현"으로, `docs/decisions.md`의 "미구현"을 "1단계 구현 · 2~4단계 미구현"으로 바꾼다. AGENTS.md의 "not yet implemented"를 지운다. 설계와 달라진 점(등록 취소는 보관으로 함, 그룹 명령은 2단계)을 §6.3과 §8.1에 적는다.
- [ ] **Step 4: 전체 확인** — Global Constraints의 두 명령이 모두 통과한다.
- [ ] **Step 5: 커밋** — `feat: 비서 설정과 1단계 문서 정리`
