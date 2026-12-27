//! Continue a conversation from an ordinary terminal in Runwick (`docs/session-import.md`).
//!
//! The CLI reopens its own conversation, so it must not run in the terminal at the same time:
//! an import waits until that CLI ended ([`running`]) and looks again right before it starts.
//! Runwick never ends the terminal's CLI and never touches the transcript.
//!
//! A program outside Runwick can only make a request appear ([`ask`]); the person accepts it.

mod discover;
mod running;
mod skill;

use crate::host::{Ctx, Host};
use crate::records::locate::Roots;
use crate::router::Router;
use crate::sessions::{self, Imported, Origin};
use crate::store::{Migration, Store, db_err, ts_to_sql};
use discover::Conversation;
use running::Scan;
use runwick_core::api::import::*;
use runwick_core::api::projects::{ById, ProjectKind, Workspace, WorkspaceId, WorkspaceQuery};
use runwick_core::api::sessions::{Restart, SessionId, StartSession, Tool};
use runwick_core::rpc::{RpcError, codes, topic};
use rusqlite::{OptionalExtension, Row, params};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

/// How often a waiting import looks whether the terminal's CLI ended.
const POLL: Duration = Duration::from_millis(700);
/// A CLI that is just ending may say nothing for a moment; after this many looks the person is asked.
const DOUBTS: u32 = 5;
/// Requests from terminals that wait for an answer, at most.
const MAX_ASKING: usize = 5;
/// The window that shows the session sets its real size.
const COLS: u16 = 120;
const ROWS: u16 = 32;

pub const MIGRATIONS: &[Migration] = &[(
    "2901_imports",
    "CREATE TABLE imports (
        id BLOB PRIMARY KEY,
        tool TEXT NOT NULL,
        conversation TEXT NOT NULL,
        title TEXT NOT NULL,
        cwd TEXT NOT NULL,
        workspace_id BLOB,
        folder TEXT NOT NULL,
        -- JSON of `api::import::Step`.
        step TEXT NOT NULL,
        chat INTEGER NOT NULL DEFAULT 0,
        -- A CLI in a terminal asked for it.
        asked INTEGER NOT NULL DEFAULT 0,
        created_at TEXT NOT NULL,
        UNIQUE (tool, conversation)
    );",
)];

pub fn register(r: &mut Router) {
    use crate::assistant::person;
    r.add_guarded::<ImportFind, _, _, _, _>(person, |ctx, (), p| async move { find(&ctx.host, p.workspace_id).await });
    r.add_guarded::<ImportOpen, _, _, _, _>(person, |ctx, (), p| async move { open(&ctx.host, p).await });
    r.add_guarded::<ImportPending, _, _, _, _>(person, |ctx, (), ()| async move {
        Ok(all(&ctx.host.store)?.into_iter().map(|r| r.import).collect())
    });
    r.add_guarded::<ImportAccept, _, _, _, _>(person, |ctx, (), p| async move { accept(&ctx.host, p).await });
    r.add_guarded::<ImportDismiss, _, _, _, _>(person, |ctx, (), p: ById| async move {
        let gone = remove(&ctx.host.store, p.id)?;
        ctx.host.bus.changed(&[TOPIC]);
        Ok(gone)
    });
    r.add_guarded::<ImportSkill, _, _, _, _>(person, |_, (), ()| async move {
        blocking(|| Ok(skill::state(&Roots::from_login_env()))).await
    });
    r.add_guarded::<ImportSetSkill, _, _, _, _>(person, |ctx, (), p: SetSkill| async move {
        let command = runwick_core::paths::bin_dir().join("runwick");
        let state = blocking(move || skill::set(&Roots::from_login_env(), &command, p.on)).await?;
        ctx.host.bus.changed(&[TOPIC]);
        Ok(state)
    });
    r.add::<ImportAsk, _, _>(|ctx: Ctx, ()| async move { ask(ctx).await });
}

/// Go on waiting for the CLIs that were still running when the host stopped.
pub fn boot(host: &Arc<Host>) {
    for row in all(&host.store).unwrap_or_default() {
        let id = row.import.id;
        let done = match row.import.step {
            Step::Waiting => {
                tokio::spawn(watch(host.clone(), id));
                continue;
            }
            // The host stopped in the middle of it.
            Step::Opening if row.asked => set_step(&host.store, id, &Step::Asking),
            Step::Opening => remove(&host.store, id),
            _ => continue,
        };
        if let Err(e) = done {
            tracing::warn!("import: cannot settle an unfinished one: {}", e.message);
        }
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, RpcError> + Send + 'static) -> Result<T, RpcError> {
    tokio::task::spawn_blocking(f).await.map_err(RpcError::internal)?
}

// ---------------------------------------------------------------------------------------------
// Stored imports

#[derive(Debug, Clone)]
struct Stored {
    import: Import,
    chat: bool,
    asked: bool,
}

fn stored(r: &Row) -> rusqlite::Result<Stored> {
    let unreadable = || Step::Failed { reason: "저장된 상태를 읽지 못했어요".into() };
    Ok(Stored {
        import: Import {
            id: r.get("id")?,
            tool: if r.get::<_, String>("tool")? == "codex" { Tool::Codex } else { Tool::Claude },
            conversation: r.get("conversation")?,
            title: r.get("title")?,
            cwd: r.get("cwd")?,
            workspace_id: r.get("workspace_id")?,
            folder: r.get("folder")?,
            step: serde_json::from_str(&r.get::<_, String>("step")?).unwrap_or_else(|_| unreadable()),
        },
        chat: r.get("chat")?,
        asked: r.get("asked")?,
    })
}

fn tool_name(tool: Tool) -> &'static str {
    if tool == Tool::Codex { "codex" } else { "claude" }
}

fn all(store: &Store) -> Result<Vec<Stored>, RpcError> {
    store
        .with(|c| c.prepare("SELECT * FROM imports ORDER BY created_at, id")?.query_map([], stored)?.collect())
        .map_err(db_err)
}

fn get(store: &Store, id: Uuid) -> Result<Option<Stored>, RpcError> {
    store.with(|c| c.query_row("SELECT * FROM imports WHERE id = ?1", [id], stored).optional()).map_err(db_err)
}

/// Keep an import; one of the same conversation that is already there stays instead.
fn keep(store: &Store, s: &Stored) -> Result<Stored, RpcError> {
    let i = &s.import;
    let tool = tool_name(i.tool);
    store
        .tx(|c| {
            c.execute(
                "INSERT OR IGNORE INTO imports
                    (id, tool, conversation, title, cwd, workspace_id, folder, step, chat, asked, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    i.id,
                    tool,
                    i.conversation,
                    i.title,
                    i.cwd,
                    i.workspace_id,
                    i.folder,
                    step_json(&i.step),
                    s.chat,
                    s.asked,
                    ts_to_sql(&runwick_core::now()),
                ],
            )?;
            let sql = "SELECT * FROM imports WHERE tool = ?1 AND conversation = ?2";
            c.query_row(sql, params![tool, i.conversation], stored)
        })
        .map_err(db_err)
}

fn step_json(step: &Step) -> String {
    serde_json::to_string(step).unwrap_or_default()
}

/// Where and how the person wants it. False when the import is gone (declined meanwhile).
fn choose(store: &Store, id: Uuid, workspace: Option<WorkspaceId>, chat: bool) -> Result<bool, RpcError> {
    let sql = "UPDATE imports SET workspace_id = ?2, chat = ?3 WHERE id = ?1";
    store.with(|c| c.execute(sql, params![id, workspace, chat])).map(|n| n == 1).map_err(db_err)
}

/// False when the import is gone.
fn set_step(store: &Store, id: Uuid, step: &Step) -> Result<bool, RpcError> {
    let sql = "UPDATE imports SET step = ?2 WHERE id = ?1";
    store.with(|c| c.execute(sql, params![id, step_json(step)])).map(|n| n == 1).map_err(db_err)
}

fn remove(store: &Store, id: Uuid) -> Result<bool, RpcError> {
    store.with(|c| c.execute("DELETE FROM imports WHERE id = ?1", [id])).map(|n| n == 1).map_err(db_err)
}

/// The session of this computer that holds a conversation.
fn holder(store: &Store, tool: Tool, conversation: &str) -> Result<Option<SessionId>, RpcError> {
    store
        .with(|c| {
            c.query_row(
                "SELECT id FROM sessions WHERE tool = ?1 AND provider_conv_id = ?2 AND origin_device IS NULL",
                params![tool_name(tool), conversation],
                |r| r.get(0),
            )
            .optional()
        })
        .map_err(db_err)
}

// ---------------------------------------------------------------------------------------------
// Where a conversation belongs

/// Workspaces of the person's projects on this computer.
fn local_workspaces(store: &Store) -> Result<Vec<Workspace>, RpcError> {
    let projects = crate::projects::list_projects(store).map_err(db_err)?;
    let normal: HashSet<Uuid> =
        projects.iter().filter(|p| p.kind == ProjectKind::Normal && !p.archived).map(|p| p.id).collect();
    let mut list = crate::projects::list_workspaces(store, &WorkspaceQuery::default()).map_err(db_err)?;
    list.retain(|w| w.remote.is_none() && normal.contains(&w.project_id));
    Ok(list)
}

/// The workspace whose folder is the closest one above `cwd`.
fn home_of<'a>(list: &'a [Workspace], cwd: &Path) -> Option<&'a Workspace> {
    let real = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    list.iter().filter(|w| real.starts_with(&w.path)).max_by_key(|w| w.path.len())
}

fn scan(host: &Host, roots: &Roots) -> Scan {
    let runs = host.sessions.running_ids().into_iter();
    let runs = runs.filter_map(|id| Some((host.sessions.live(host, id)?.pid?, id))).collect();
    Scan::now(roots, &runs)
}

async fn find(host: &Arc<Host>, workspace: WorkspaceId) -> Result<Vec<Found>, RpcError> {
    let host = host.clone();
    blocking(move || {
        let ws = local(&host.store, workspace)?;
        let list = local_workspaces(&host.store)?;
        let roots = Roots::from_login_env();
        // A folder that is gone cannot be continued in.
        let inside = |cwd: &Path| home_of(&list, cwd).is_some_and(|w| w.id == ws.id) && cwd.is_dir();
        let found = discover::list(&roots, Path::new(&ws.path), inside);
        let scan = scan(&host, &roots);
        found
            .into_iter()
            .map(|c| {
                Ok(Found {
                    running: scan.of(c.tool, &c.id, &c.cwd),
                    session: holder(&host.store, c.tool, &c.id)?.or_else(|| scan.session(c.tool, &c.id)),
                    tool: c.tool,
                    conversation: c.id,
                    title: c.title,
                    cwd: c.cwd,
                    last_active_at: c.last_active_at,
                })
            })
            .collect()
    })
    .await
}

fn local(store: &Store, id: WorkspaceId) -> Result<Workspace, RpcError> {
    let ws = crate::projects::get_workspace(store, id)?;
    if ws.remote.is_some() {
        return Err(RpcError::invalid("다른 기기의 대화는 그 기기에서 가져올 수 있어요"));
    }
    Ok(ws)
}

/// What the CLI saved of a conversation, read again: a caller's word about it is not used.
async fn saved(tool: Tool, conversation: String) -> Result<Conversation, RpcError> {
    blocking(move || {
        discover::one(&Roots::from_login_env(), tool, &conversation)
            .ok_or_else(|| RpcError::not_found("저장된 대화를 찾지 못했어요"))
    })
    .await
}

// ---------------------------------------------------------------------------------------------
// The person

async fn open(host: &Arc<Host>, p: ImportStart) -> Result<Import, RpcError> {
    let ws = local(&host.store, p.workspace_id)?;
    let c = saved(p.tool, p.conversation).await?;
    let new = Stored {
        import: Import {
            id: Uuid::now_v7(),
            tool: c.tool,
            conversation: c.id,
            title: c.title,
            cwd: c.cwd,
            workspace_id: Some(ws.id),
            folder: ws.path,
            step: Step::Opening,
        },
        chat: p.chat,
        asked: false,
    };
    let id = keep(&host.store, &new)?.import.id;
    choose(&host.store, id, Some(ws.id), p.chat)?;
    let done = proceed(host, id, false).await;
    if done.is_err() {
        // The dialog shows why; nothing is left waiting.
        remove(&host.store, id)?;
        host.bus.changed(&[TOPIC]);
    }
    done
}

fn gone() -> RpcError {
    RpcError::not_found("이미 처리했거나 취소한 요청이에요")
}

async fn accept(host: &Arc<Host>, p: Accept) -> Result<Import, RpcError> {
    let import = get(&host.store, p.id)?.ok_or_else(gone)?.import;
    let mut workspace = import.workspace_id;
    if workspace.is_none() {
        workspace = Some(crate::projects::open_folder(&host.store, &import.folder)?.workspace.id);
        host.bus.changed(&[topic::PROJECTS, topic::WORKSPACES]);
    }
    choose(&host.store, p.id, workspace, p.chat)?;
    let done = proceed(host, p.id, p.ended).await;
    if done.is_err() {
        // Back to the question, to try again.
        let step = if import.step == Step::Opening { Step::Asking } else { import.step };
        set_step(&host.store, p.id, &step)?;
        host.bus.changed(&[TOPIC]);
    }
    done
}

/// The person wants it: open it now, or say what it waits for. A finished one is not kept, its
/// caller shows it.
async fn proceed(host: &Arc<Host>, id: Uuid, ended: bool) -> Result<Import, RpcError> {
    let (row, next) = advance(host, id, ended).await?;
    let mut import = row.import;
    import.step = next.step();
    if let Next::Open { .. } = next {
        if !remove(&host.store, id)? {
            return Err(take_back(host, next).await);
        }
    } else if !set_step(&host.store, id, &import.step)? {
        return Err(gone());
    }
    if import.step == Step::Waiting {
        tokio::spawn(watch(host.clone(), id));
    }
    host.bus.changed(&[TOPIC]);
    Ok(import)
}

/// Wait until the terminal's CLI ended, then open the conversation for whichever window looks.
async fn watch(host: Arc<Host>, id: Uuid) {
    let mut doubts = 0;
    loop {
        tokio::time::sleep(POLL).await;
        if !matches!(get(&host.store, id), Ok(Some(row)) if row.import.step == Step::Waiting) {
            return;
        }
        let next = match advance(&host, id, false).await {
            Ok((_, Next::Wait)) => {
                doubts = 0;
                continue;
            }
            Ok((_, Next::Doubt)) if doubts < DOUBTS => {
                doubts += 1;
                continue;
            }
            Ok((_, next)) => next,
            Err(e) => Next::Fail(e.message),
        };
        match set_step(&host.store, id, &next.step()) {
            Ok(true) => {}
            Ok(false) => {
                take_back(&host, next).await;
            }
            Err(e) => tracing::warn!("import: cannot save its state: {}", e.message),
        }
        host.bus.changed(&[TOPIC]);
        return;
    }
}

/// What came of a look at the conversation.
#[derive(Debug, Clone)]
enum Next {
    Wait,
    Doubt,
    Open { session: SessionId, new: bool, started: bool },
    Fail(String),
}

impl Next {
    fn step(&self) -> Step {
        match self {
            Next::Wait => Step::Waiting,
            Next::Doubt => Step::Unsure,
            Next::Open { session, .. } => Step::Opened { session: *session },
            Next::Fail(reason) => Step::Failed { reason: reason.clone() },
        }
    }
}

/// The person called it off while it was opening: undo what was done for it.
async fn take_back(host: &Arc<Host>, next: Next) -> RpcError {
    let undone = match next {
        Next::Open { session, new: true, .. } => sessions::discard(host, session).await,
        Next::Open { session, started: true, .. } => sessions::stop_session(host, session, true).await,
        _ => Ok(()),
    };
    if let Err(e) = undone {
        tracing::warn!("import: cannot undo a declined one: {}", e.message);
    }
    gone()
}

/// Look whether the conversation is free and open it at once if so. One at a time: nothing else
/// may open the same conversation between the look and the start.
async fn advance(host: &Arc<Host>, id: Uuid, ended: bool) -> Result<(Stored, Next), RpcError> {
    let _one = host.importing.lock().await;
    // Read under the lock: it may have been declined, or opened, while this waited.
    let row = get(&host.store, id)?.ok_or_else(gone)?;
    let i = &row.import;
    let shown = |session| Next::Open { session, new: false, started: false };
    if let Step::Opened { session } = i.step {
        return Ok((row, shown(session)));
    }
    let (h, tool, conversation, cwd) = (host.clone(), i.tool, i.conversation.clone(), i.cwd.clone());
    let (state, ours) = blocking(move || {
        let scan = scan(&h, &Roots::from_login_env());
        Ok((scan.of(tool, &conversation, &cwd), scan.session(tool, &conversation)))
    })
    .await?;
    let held = holder(&host.store, i.tool, &i.conversation)?;
    if let Some(session) = held.or(ours)
        && (!row.asked || host.sessions.running_ids().contains(&session))
    {
        show_again(host, session)?;
        return Ok((row, shown(session)));
    }
    match state {
        Running::Yes => return Ok((row, Next::Wait)),
        Running::Unknown if !ended => return Ok((row, Next::Doubt)),
        _ => {}
    }
    if !set_step(&host.store, id, &Step::Opening)? {
        return Err(gone());
    }
    host.bus.changed(&[TOPIC]);
    let next = match held {
        // Runwick had it before the person went on in the terminal.
        Some(session) => {
            show_again(host, session)?;
            let p = Restart { id: session, resume: true, cols: COLS, rows: ROWS };
            sessions::restart_expected(host.clone(), p, None).await?;
            Next::Open { session, new: false, started: true }
        }
        None => Next::Open { session: start(host, &row).await?, new: true, started: true },
    };
    Ok((row, next))
}

/// The session is back in the lists if it was archived or its tab was closed.
fn show_again(host: &Host, id: SessionId) -> Result<(), RpcError> {
    use runwick_core::api::sessions::SessionUpdate;
    sessions::update_session(
        host,
        SessionUpdate { id, archived: Some(false), hidden: Some(false), ..Default::default() },
    )
    .map(|_| ())
}

async fn start(host: &Arc<Host>, row: &Stored) -> Result<SessionId, RpcError> {
    let i = &row.import;
    let workspace_id = i.workspace_id.ok_or_else(|| RpcError::invalid("열 작업 공간이 없어요"))?;
    if !Path::new(&i.cwd).is_dir() {
        return Err(RpcError::invalid(format!("작업 폴더를 찾을 수 없어요: {}", i.cwd)));
    }
    // It may have been deleted while it waited.
    saved(i.tool, i.conversation.clone()).await?;
    let p = StartSession {
        workspace_id,
        tool: i.tool,
        title: Some(i.title.clone()),
        initial_prompt: None,
        parent_id: None,
        role: None,
        cols: COLS,
        rows: ROWS,
        chat: row.chat,
    };
    let import = Some(Imported { conversation: i.conversation.clone(), cwd: i.cwd.clone() });
    let info = sessions::start_session_from(host.clone(), p, Origin { import, ..Default::default() }).await?;
    Ok(info.session.id)
}

// ---------------------------------------------------------------------------------------------
// The terminal

/// `runwick import` in a terminal: put a request before the person, nothing more. The host looks
/// up itself which conversation the calling process belongs to.
async fn ask(ctx: Ctx) -> Result<Asked, RpcError> {
    let Some(pid) = ctx.client.peer_pid() else {
        return Err(RpcError::new(codes::DENIED, "어느 터미널에서 온 요청인지 알 수 없어요"));
    };
    if crate::collab::peer_session(&ctx.host, &ctx.client).is_some() {
        return Err(RpcError::invalid("이 대화는 이미 Runwick 안에서 실행 중이에요"));
    }
    let above = blocking(move || Ok(running::conversation_above(&Roots::from_login_env(), pid))).await?;
    let (tool, id) = match above {
        Some(Ok(found)) => found,
        Some(Err(tool)) => {
            return Err(RpcError::not_found(format!(
                "실행 중인 {} 대화를 확인하지 못했어요. Runwick의 ＋ 옆 메뉴에서 '터미널 대화 가져오기…'를 눌러 주세요",
                tool.label()
            )));
        }
        None => return Err(RpcError::invalid("터미널의 Claude Code나 Codex 대화 안에서 실행해 주세요")),
    };
    let c = saved(tool, id).await?;
    let list = local_workspaces(&ctx.host.store)?;
    let cwd = PathBuf::from(&c.cwd);
    let ws = home_of(&list, &cwd);
    let folder = match ws {
        Some(w) => w.path.clone(),
        None => crate::git::find_repo_root(&cwd).unwrap_or(cwd).to_string_lossy().into_owned(),
    };
    let rows = all(&ctx.host.store)?;
    let mut known = false;
    for r in rows.iter().filter(|r| r.import.tool == tool && r.import.conversation == c.id) {
        // One that is over (and nobody took note of) makes room for the new request.
        known = !matches!(r.import.step, Step::Failed { .. } | Step::Opened { .. });
        if !known {
            remove(&ctx.host.store, r.import.id)?;
        }
    }
    if !known && rows.iter().filter(|r| r.import.step == Step::Asking).count() >= MAX_ASKING {
        return Err(RpcError::new(codes::BUSY, "답을 기다리는 요청이 많아요. Runwick 창에서 먼저 답해 주세요"));
    }
    let row = keep(
        &ctx.host.store,
        &Stored {
            import: Import {
                id: Uuid::now_v7(),
                tool,
                conversation: c.id,
                title: c.title,
                cwd: c.cwd,
                workspace_id: ws.map(|w| w.id),
                folder,
                step: Step::Asking,
            },
            chat: false,
            asked: true,
        },
    )?;
    ctx.host.bus.changed(&[TOPIC]);
    Ok(Asked { tool, title: row.import.title, folder: row.import.folder })
}
