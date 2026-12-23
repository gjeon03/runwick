# 모아 보기 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans. Steps use checkbox (`- [ ]`) syntax.

**Goal:** One screen that holds sessions of different projects as tabs and splits, exactly like the screen of one project.

**Architecture:** One more `TabSet` under a key that is no workspace (`WsKey::GATHER`). `UiState.gathering` says that the center shows it; `UiState::shown()` is the key of the set on screen. While gathering, `selected_ws` follows the focused pane, so files, title bar, notes and new sessions belong to that project without changes.

**Spec:** `docs/decisions.md`, 2026-12-23 여러 프로젝트의 세션 모아 보기

## Global Constraints

- Closing a tab here never stops or hides a session. No host change, no new host method.
- Workers are not added by themselves; the tab only counts them. The assistant is kept out.
- One set only. Not called 핀 or 즐겨찾기.

## Review Focus

1. A project's own tabs and splits change because of something done in 모아 보기, or the reverse.
2. A shell in 모아 보기 is stopped by × or ⌘W.
3. Keys go to another session than the focused pane after switching between 모아 보기 and a project.
4. A session's device is away, or its session list has not arrived: its tab must stay.
5. Unsaved documents opened here are missed when a worktree folder is removed.

### Task 1: State
- [ ] `WsKey::GATHER`, `UiState { gathering }`, `shown()`, `place_for(ws)`; own right-panel state; saved and kept by `layout::validate`.

### Task 2: `shell/gather.rs`
- [ ] `open`, `add`, `remove`, `has`, `home`, `sync`, `follow`, `started`; ×/⌘W only removes; a new or handed-over session started here stays here; opening a session that is here selects it here.

### Task 3: Surfaces
- [ ] Sidebar row, rail button, palette, session and tab menus, `＋` and empty-screen dialog, split picker entry, project name and worker count on tabs.

### Task 4: Docs and checks
- [ ] ui-spec S02, user-flows F02, decisions; suite, clippy, fmt; a real window with fake CLIs; one review.
