# 작업자 drawer와 일 나누기 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans. Steps use checkbox (`- [ ]`) syntax.

**Goal:** Watch and talk to workers beside the usable original conversation, let the CLI split work, and make a worktree only after the person allows it.

**Architecture:** The right panel's worker detail becomes a drawer (`views/collab/drawer.rs`); the preview over the center (`peek.rs`) goes. The host holds an agent's `--split` until a window answers (`collab/split_ask.rs`, in memory). The launch guidance has two texts.

**Spec:** `docs/decisions.md`, 2026-12-23 작업자 drawer와 일 나누기

## Global Constraints

- `collab.answer_split` is for windows only. Workers stay terminal runs.
- One interactive view per session: a worker shown in a visible center pane is view-only in the drawer.
- UI text Korean, code English, width 120, clippy `-D warnings`, temporary `RUNWICK_HOME`, no Co-Authored-By.

## Review Focus

1. The person never answers, or the command is killed: no worktree, and the same command later continues.
2. An agent answers its own request, or asks again under another branch after a refusal.
3. Keys typed while the drawer opens by itself still reach the original conversation.
4. A worker terminal wider than the drawer: its last lines and its right side can be reached.
5. The focused pane changes while `직접 대화` is on.

### Task 1: `일 나누기` setting and guidance
- [ ] `CollabSettings.split_work: bool` (serde default true); `guidance::text(eager)`; tests in `guidance.rs`: old saved settings read as eager, both texts reach Claude and Codex.

### Task 2: An agent's `--split` waits for the person
- [ ] `SplitAsk { id, parent_id, branch, title, created_at }`, `Overview.split_asks`, `CollabAnswerSplit(AnswerSplit { id, allow })`; `split_ask::ask(host, parent, branch, title)`; tests in `collab_flow.rs`: allow, refuse, killed command, agent cannot answer.

### Task 3: The drawer
- [ ] `PanelDetail::Worker { host, session, face: Option<Face> }`, `UiState::replace_panel`, `worker_width`; `drawer.rs`; remove `peek.rs`; tests: faces, tabs, width, view-only input, direct conversation in place.

### Task 4: Opens by itself, split request bar, settings
- [ ] `drawer::watch`; bar above the asking session and in the drawer; `일 나누기` in 설정 › 협업; tests for each.

### Task 5: Docs and checks
- [ ] `docs/ui-spec.md` S04–S05, `docs/orchestration.md`; full suite, clippy, fmt; a real window with fake CLIs; one review of the branch.
