# 프로젝트 세션 채팅 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Project sessions of Claude Code and Codex are used as a chat (box, live answers, permission buttons, images) instead of a strip of the CLI's terminal.

**Architecture:** The host already runs the assistant as a chat; the two checks that limit it to the assistant are widened to local project sessions without a parent. The window keeps `views/assistant/chat` where it is, frees it from the assistant panel's focus and grid, and draws it in session panes from `views/conversation.rs`. Images travel as base64 in `chat.send` and are never written to disk by Runwick.

**Tech Stack:** Rust 2024, egui 0.37, `image` 0.25 (png, already used), `base64` 0.22 (new direct dependency of `runwick-app` only; already in `Cargo.lock`).

**Spec:** `docs/assistant-chat.md` §7

## Global Constraints

- Eligible: this computer's host, tool Claude or Codex, `parent_id` none, `origin_device` none. Workers, remote devices, other computers' records and shells keep today's view.
- Runwick never restarts a run because of a default view or `모든 세션에 적용`; only a press in that session does.
- Images: no limit of our own on their number or single size (the person's decision; a refusal of the CLI or service is shown in the chat). 11 MiB together (decoded), because one wire frame is 16 MiB. Long side at most 2576 px for pasted images and PNG files; types `image/png`, `image/jpeg`, `image/gif`, `image/webp`.
- `chat.*` stays window-only. `ctl` allow rules go to the assistant's runs only.
- UI text Korean, code and comments English, rustfmt width 120, clippy `-D warnings`. Never the name of the older app.
- Tests and manual runs use a temporary `RUNWICK_HOME`. `export DEVELOPER_DIR=/Library/Developer/CommandLineTools`.
- Branch `feat/session-chat`. Commit messages Korean with an English type, no Co-Authored-By.

## Review Focus

1. A message with 11 MiB of images reaches the CLI whole through the pipe while it is slow to read (Task 2).
2. A failed send gives back the text and the images, before what was written since (Task 4).
3. A worker's result reaches a parent that runs as a chat, also when it arrives during an answer (Task 1).
4. `모든 세션에 적용` with several running sessions leaves every run as it is (Task 3).
5. A note sent to a session that runs as a chat lands in its box, not nowhere (Task 3).

---

### Task 1: The host chats with project sessions

**Files:**
- Modify: `crates/runwick-core/src/api/sessions.rs` (`StartSession`), `crates/runwick-host/src/chat/mod.rs`, `crates/runwick-host/src/sessions/mod.rs` (`start_session_from`, `Origin`), `sessions/record.rs` (`insert`), `sessions/run.rs` (rules), every `StartSession { .. }` literal
- Test: `crates/runwick-host/tests/assistant_chat.rs`, `crates/runwick-host/tests/collab_flow.rs`

**Interfaces:**
- Produces: `StartSession.chat: bool` (`#[serde(default)]`); `pub(crate) fn chat::can(store: &Store, s: &Session) -> bool`, used by `own` and `wanted`.

- [ ] **Step 1: Failing tests.** Replace `other_sessions_have_no_chat`:
  - `a_project_session_chats`: `StartSession { chat: true, .. }` for Claude and Codex; `chat.get` says `Mode::Chat` and `running`; "hello" gives `["echo: hello"]`.
  - `workers_and_shells_have_no_chat`: `chat.get` and `chat.send` fail with `UNSUPPORTED` for a session with a `parent_id` and for a shell; a worker started with `chat: true` runs in a terminal.
  - `a_project_session_moves_between_chat_and_terminal`: terminal run → `Mode::Chat` ends the run → a message runs it as a chat → `Mode::Terminal` runs it in a terminal. With no run, `Mode::Terminal` is saved and starts nothing.
  - `only_the_assistant_gets_ctl_rules`: a project folder whose `.claude/settings.json` has the `ctl` rules; the arguments of its chat run have no `--allowedTools`.
  - in `collab_flow.rs`, `a_parent_that_chats_gets_the_result`: the worker reports once while the parent is idle and once during an answer; both arrive as `Body::Sent { by_runwick: true, .. }`, the second after the answer.
- [ ] **Step 2:** `cargo test -p runwick-host --test assistant_chat --test collab_flow -- --test-threads=2`. Expected: does not compile (`chat` is no field of `StartSession`).
- [ ] **Step 3: Implement.** `can` = agent, no `origin_device`, and (the assistant or no parent). `start_session_from` sets `origin.chat` for an eligible `p.chat`; `record::insert` saves the mode when `origin.assistant || origin.chat`. `run.rs` asks `is_assistant` before `kept_rules`. `set_mode` to `Terminal` without a run starts one for the assistant only. The error of `own` becomes `이 세션은 채팅으로 쓸 수 없어요`.
- [ ] **Step 4:** Same command. Expected: all pass.
- [ ] **Step 5: Commit** `feat: 프로젝트 세션을 채팅으로 실행하기`

### Task 2: Images in a message

**Files:**
- Modify: `crates/runwick-core/src/api/chat.rs`, `crates/runwick-host/src/chat/{mod,claude,codex}.rs`, the fake CLIs in `crates/runwick-host/tests/common/`
- Test: the `tests` modules of those files, `crates/runwick-host/tests/assistant_chat.rs`

**Interfaces:**
- Produces, in `runwick_core::api::chat`: `struct ChatImage { media_type: String, data: String }` (base64); `ChatMessage.images: Vec<ChatImage>` and `Body::Sent.images: u32`, both `#[serde(default)]`; `const MAX_IMAGES_TOTAL: usize = 11 * 1024 * 1024`; `fn check_images(&[ChatImage]) -> Result<(), &'static str>`. In the host: `say(&mut self, text: &str, images: &[ChatImage], ..)` on `Chat`, `Claude` and `Codex`.

- [ ] **Step 1: Failing tests.**
  - `check_images_keeps_the_limits`: 30 small ones pass; one of 11 MiB passes; two that are together over `MAX_IMAGES_TOTAL` fail; `image/svg+xml` fails; text that is no base64 fails. Sizes come from the length of the base64 text.
  - Claude: content is `[{"type":"text",..}, {"type":"image","source":{"type":"base64","media_type":"image/png","data":"AAAA"}}]`; without images it stays a string; without text there is no text block.
  - Codex: input is the text item, then `{"type":"image","url":"data:image/png;base64,AAAA"}`; a message sent before the thread is open keeps its images.
  - `images_reach_the_cli_whole`: 11 MiB in three images to a fake CLI that waits 300 ms before reading and answers with the number of bytes it got; the item says `images: 3`; a message with an image and no text is accepted; one with neither fails with `보낼 글이 없어요`.
- [ ] **Step 2:** `cargo test -p runwick-core -p runwick-host chat -- --test-threads=2`. Expected: does not compile.
- [ ] **Step 3: Implement** to the interfaces above. `send` calls `check_images` before anything starts.
- [ ] **Step 4:** Same command. Expected: all pass.
- [ ] **Step 5: Commit** `feat: 채팅 메시지에 이미지 넣기`

### Task 3: Session panes show the chat

**Files:**
- Modify: `crates/runwick-app/src/views/conversation.rs`, `views/assistant/chat/{mod,composer,rows}.rs`, `views/assistant/panel.rs`, `views/notes/target.rs`, `terminal/mod.rs`, the three `StartSession` calls (`shell/actions.rs`, `views/split/mod.rs`, `views/timeline/handover.rs`)
- Test: `views/conversation/tests.rs`, `views/assistant/chat/tests.rs`, tests of `views/notes`

**Interfaces:**
- Consumes: `StartSession.chat` and the host behavior of Task 1.
- Produces, in `views::assistant::chat`: `fn eligible(host: HostKey, s: &Session) -> bool`; `fn set_mode(app, session: SessionId, mode: Mode, grid: (u16, u16))`; `fn focus(app, session: SessionId)` (a flag of each chat, instead of `app.feat.assistant.focus` inside the module); `fn insert(app, session: SessionId, text: &str)` (end of the draft, own line); `fn running(app, session: SessionId) -> Option<(bool, Mode)>`. In `terminal`: `fn take_focus(app, host, session) -> bool`. In `views::conversation`: `enum PaneFace { Chat, DialogueOverTerminal, Terminal, TerminalOverChat }` and `fn pane_face(dialogue: bool, running: bool, mode: Mode) -> PaneFace`.

- [ ] **Step 1: Failing tests.**
  - `pane_face`: dialogue with no run → `Chat` for both modes; dialogue with a terminal run → `DialogueOverTerminal`; terminal view with a chat run → `TerminalOverChat`; every other terminal view → `Terminal`.
  - `the_tabs_change_the_run_and_the_default_does_not`: a press on `대화` sends one `chat.mode`; `모든 세션에 적용` with three running sessions sends none.
  - `the_bar_changes_the_run`: `[채팅으로 바꾸기]` sends `chat.mode`; it is off with `답이 끝나면 바꿀 수 있어요` while busy, and is `[터미널 보기]` with `터미널에서 확인을 기다리고 있어요` while the CLI asks.
  - `workers_and_devices_keep_the_strip`: `CLI 입력` is still drawn for a worker and for a device's session.
  - `new_sessions_follow_the_default`: `conversation_default` gives `chat: true` for Claude and Codex, false for a shell and for a device.
  - `a_note_goes_into_the_box`: `CLI에 보내기` to a chat run changes its draft and sends nothing.
  - `focus_goes_to_the_chat_that_was_asked`: with the panel and a pane on screen, `focus` moves the keyboard to that session's box only.
- [ ] **Step 2:** `cargo test -p runwick-app conversation chat notes`. Expected: does not compile.
- [ ] **Step 3: Implement.** Only `conversation::show` offers the chat; `show_with_cards` (assistant panel) stays as it is. `DialogueOverTerminal` draws `transcript::show` with a 44 px bar in place of the CLI strip; `TerminalOverChat` draws the same bar and nothing else. Cards passed to `chat::show` are `&[]`. The hint is `비서에게 부탁하기` for the assistant and `{tool}에게 메시지 보내기` otherwise. Bar texts: `터미널로 실행 중이에요` / `채팅으로 실행 중이에요`, buttons `채팅으로 바꾸기` / `터미널로 바꾸기`.
- [ ] **Step 4:** Same command. Expected: all pass.
- [ ] **Step 5: Commit** `feat: 프로젝트 세션의 대화 보기를 채팅으로 바꾸기`

### Task 4: Paste and drop images

**Files:**
- Create: `crates/runwick-app/src/views/assistant/chat/images.rs`
- Modify: `chat/{mod,composer,rows}.rs`, `crates/runwick-app/src/shell/mod.rs` (`dropped_folders`), `crates/runwick-app/Cargo.toml`
- Test: `chat/images.rs`, `chat/tests.rs`

**Interfaces:**
- Consumes: `ChatImage`, `check_images` and the limits of Task 2; `insert` of Task 3.
- Produces: `struct Attached { image: ChatImage, name: String, thumb: Option<egui::TextureHandle> }`; `fn from_pixels(&ColorImage) -> Result<ChatImage, String>`; `fn from_file(&Path) -> Result<Option<ChatImage>, String>` (`None`: no image, told by its first bytes, not its name); `fn chat::drop_files(app, &[PathBuf]) -> bool` (false: no chat to take them).

- [ ] **Step 1: Failing tests.**
  - `a_large_picture_is_made_smaller`: 3000×2000 becomes 2576×1717; 800×600 stays.
  - `a_file_is_known_by_its_content`: a PNG named `.txt` is an image, a text named `.png` is none; a JPEG keeps its bytes.
  - `a_failed_send_gives_everything_back`: text and two images return, before what was written since.
  - `an_image_alone_can_be_sent`; `too_much_at_once_is_said_before_sending`: over the total, the toast `이미지가 너무 커요. 합쳐서 11MB까지 보낼 수 있어요`, and text and images stay.
  - `dropped_files_find_their_chat`: to the chat with the keyboard, else the only one shown; with two and no keyboard, the toast `파일을 받을 채팅의 입력창을 먼저 눌러 주세요`; folders still open as projects; any other file puts its path into the draft.
- [ ] **Step 2:** `cargo test -p runwick-app chat`. Expected: does not compile.
- [ ] **Step 3: Implement.** Take `Event::PasteImage` only while the box has the keyboard. Scale and encode on a background thread. Thumbnails of 48 px stand in one row above the text, which scrolls sideways, with a remove button (`이미지 빼기`); a file without decoded pixels shows an icon and its name. Sent messages show `이미지 N장`.
- [ ] **Step 4:** Same command. Expected: all pass.
- [ ] **Step 5: Commit** `feat: 채팅에 이미지 붙여넣기와 끌어 놓기`

### Task 5: Documents and the real thing

**Files:**
- Modify: `docs/assistant-chat.md` (§6 first line, §7 results), `docs/decisions.md` (entry 2026-12-22), `docs/ui-spec.md` (session view), `docs/verification` (as earlier entries do)

- [ ] **Step 1:** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace --no-fail-fast -- --test-threads=2`. Expected: clean, 0 failed.
- [ ] **Step 2:** In a debug window with a temporary `RUNWICK_HOME` and the real Claude Code and Codex: new session as a chat, a pasted screenshot whose text both CLIs read back (Codex by data URL; if it misreads, compare with `localImage`), a permission allowed, 25 images at once, a refused image and whether the next message still works after it (if not, stop and tell the person), chat → terminal → chat with the earlier words remembered, a worker's result coming back into the chat. Expected: each seen on a snapshot.
- [ ] **Step 3:** Write down what was decided and what was seen, including what was not checked.
- [ ] **Step 4: Commit** `docs: 프로젝트 세션 채팅 결정과 확인 기록`
