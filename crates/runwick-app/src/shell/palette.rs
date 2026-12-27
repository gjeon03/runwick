//! Command palette (⌘K): fuzzy search over commands, projects, workspaces and sessions.
//! ↑/↓ moves, Enter runs, Esc closes and returns focus.

use super::{actions, data, panes, widgets};
use crate::App;
use crate::client::HostKey;
use crate::icons;
use crate::state::layout::{Direction, Preset};
use crate::state::{Modal, RightPanel, SidebarMode, TabKind, WsKey};
use crate::theme::{self, c, font, icon_font, medium, size};
use egui::{Align2, CornerRadius, Key, Pos2, Rect, RichText, Sense, Vec2};
use runwick_core::api::projects::ProjectId;
use runwick_core::api::sessions::{SessionId, Tool};

#[derive(Default)]
pub struct State {
    query: String,
    sel: usize,
    focus: bool,
    scroll_to_sel: bool,
    return_focus: Option<egui::Id>,
}

pub fn open(app: &mut App, ctx: &egui::Context) {
    let st = &mut app.shell.palette;
    st.query.clear();
    st.sel = 0;
    st.focus = true;
    st.return_focus = ctx.memory(|m| m.focused());
    app.ui.palette_open = true;
}

pub fn close(app: &mut App, ctx: &egui::Context) {
    app.ui.palette_open = false;
    if let Some(id) = app.shell.palette.return_focus.take() {
        ctx.memory_mut(|m| m.request_focus(id));
    }
}

#[derive(Clone)]
enum Action {
    NewSession,
    NewNote,
    Memo,
    Assistant,
    Note(uuid::Uuid),
    OpenFolder,
    NewProject,
    Import,
    Settings,
    History,
    Timeline,
    Gather,
    SplitWork,
    Quit,
    Activity,
    ToggleSidebar,
    Pane(panes::Command),
    Files,
    Project(ProjectId),
    Workspace(ProjectId, WsKey),
    Session { project: ProjectId, ws: WsKey, session: SessionId, hidden: bool, worker: bool },
}

#[derive(Clone)]
enum Mark {
    Icon(&'static str),
    Tool(Tool),
}

#[derive(Clone)]
struct Entry {
    title: String,
    sub: String,
    mark: Mark,
    hint: &'static str,
    action: Action,
}

/// Subsequence match with bonuses for consecutive letters and word starts. `None` if the
/// query letters do not all appear in order.
pub fn fuzzy(query: &str, text: &str) -> Option<i32> {
    let q: Vec<char> = query.to_lowercase().chars().filter(|c| !c.is_whitespace()).collect();
    if q.is_empty() {
        return Some(0);
    }
    let t: Vec<char> = text.to_lowercase().chars().collect();
    let mut score = 0;
    let mut qi = 0;
    let mut prev_match: Option<usize> = None;
    let mut first = None;
    for (i, ch) in t.iter().enumerate() {
        if qi < q.len() && *ch == q[qi] {
            score += 10;
            if prev_match == Some(i.wrapping_sub(1)) {
                score += 8;
            }
            if i == 0 || matches!(t[i - 1], ' ' | '/' | '-' | '_' | '.' | '·') {
                score += 6;
            }
            first.get_or_insert(i);
            prev_match = Some(i);
            qi += 1;
        }
    }
    if qi < q.len() {
        return None;
    }
    Some(score - first.unwrap_or(0) as i32 - (t.len() as i32 / 8))
}

fn commands(app: &App) -> Vec<Entry> {
    let cmd = |title: &str, sub: &str, glyph: &'static str, hint: &'static str, action: Action| Entry {
        title: title.into(),
        sub: sub.into(),
        mark: Mark::Icon(glyph),
        hint,
        action,
    };
    let collapsed = app.ui.sidebar_collapsed;
    let mut entries = vec![
        cmd("새 노트", "프로젝트에 노트를 만들어요", icons::FILE_TEXT, "", Action::NewNote),
        cmd("전역 메모", "모든 프로젝트에서 같은 메모를 열어요", icons::FILE_TEXT, "⌘⇧M", Action::Memo),
        cmd("비서 열기", "Runwick을 대신 다루는 CLI 대화를 열고 닫아요", icons::BOT, "⌘J", Action::Assistant),
        cmd("새 세션", "선택한 작업 공간에서 CLI 시작", icons::PLUS, "⌘T", Action::NewSession),
        cmd("폴더 열기", "폴더를 프로젝트로 열기", icons::FOLDER_PLUS, "⌘O", Action::OpenFolder),
        cmd("새 프로젝트", "새 폴더를 만들어 프로젝트로 추가", icons::FOLDER_GIT_2, "", Action::NewProject),
        cmd("터미널 대화 가져오기", "터미널에서 하던 대화를 여기서 이어하기", icons::DOWNLOAD, "", Action::Import),
        cmd("대화 검색", "기록과 핀", icons::HISTORY, "⌘⇧F", Action::History),
        cmd("전체 활동", "확인할 일과 실행 중인 작업", icons::ACTIVITY, "", Action::Activity),
        cmd("타임라인", "선택한 프로젝트의 타임라인", icons::CHART_GANTT, "", Action::Timeline),
        cmd("모아 보기", "여러 프로젝트의 세션을 한 화면에서", icons::LAYERS, "", Action::Gather),
        cmd("분리해서 작업", "worktree 공간을 만들어 따로 작업", icons::GIT_BRANCH, "", Action::SplitWork),
        cmd("파일 보기", "사이드바를 파일 목록으로", icons::FOLDER_OPEN, "", Action::Files),
        cmd(
            if collapsed { "사이드바 펼치기" } else { "사이드바 접기" },
            "탐색 영역",
            icons::PANEL_LEFT,
            "",
            Action::ToggleSidebar,
        ),
        cmd("설정", "CLI 도구, 환경변수, 기기, 백업", icons::SLIDERS_HORIZONTAL, "⌘,", Action::Settings),
        cmd("작업까지 종료…", "실행 중인 작업을 확인하고 멈춘 뒤 종료", icons::POWER, "", Action::Quit),
    ];
    entries.extend(pane_commands(app.ui.current_tabset().is_some_and(|s| s.zoomed)));
    entries
}

fn pane_commands(zoomed: bool) -> Vec<Entry> {
    use panes::Command;
    let entries = [
        ("오른쪽으로 나누기", "오른쪽 칸에 열 CLI, 탭, 파일 고르기", "⌘D", Command::Split(Direction::Right)),
        ("아래로 나누기", "아래 칸에 열 CLI, 탭, 파일 고르기", "⌘⇧D", Command::Split(Direction::Down)),
        ("왼쪽으로 나누기", "왼쪽 칸에 열 CLI, 탭, 파일 고르기", "", Command::Split(Direction::Left)),
        ("위로 나누기", "위 칸에 열 CLI, 탭, 파일 고르기", "", Command::Split(Direction::Up)),
        ("왼쪽 칸으로 이동", "현재 배치에서 왼쪽에 있는 칸 선택", "⌘⌥←", Command::Focus(Direction::Left)),
        ("오른쪽 칸으로 이동", "현재 배치에서 오른쪽에 있는 칸 선택", "⌘⌥→", Command::Focus(Direction::Right)),
        ("위 칸으로 이동", "현재 배치에서 위에 있는 칸 선택", "⌘⌥↑", Command::Focus(Direction::Up)),
        ("아래 칸으로 이동", "현재 배치에서 아래에 있는 칸 선택", "⌘⌥↓", Command::Focus(Direction::Down)),
        ("이전 칸으로 이동", "배치 순서대로 이전 칸 선택", "⌘[", Command::Cycle(true)),
        ("다음 칸으로 이동", "배치 순서대로 다음 칸 선택", "⌘]", Command::Cycle(false)),
        (
            if zoomed { "칸 확대 해제" } else { "현재 칸 확대" },
            "기존 배치를 보존하며 현재 칸만 크게 보기",
            "⌘⇧Enter",
            Command::Zoom,
        ),
        ("칸 크기 균등하게", "모든 분할의 칸 크기를 같은 비율로 맞추기", "⌘⌃=", Command::Equalize),
        ("배치: 좌우 2칸", "열린 탭을 좌우로 똑같이 배치", "", Command::Preset(Preset::Columns2)),
        ("배치: 위아래 2칸", "열린 탭을 위아래로 똑같이 배치", "", Command::Preset(Preset::Rows2)),
        ("배치: 3열", "열린 탭을 세 열로 배치", "", Command::Preset(Preset::Columns3)),
        ("배치: 2×2", "열린 탭을 두 행과 두 열로 배치", "", Command::Preset(Preset::Grid)),
        (
            "칸 경계 왼쪽으로 이동",
            "가장 가까운 세로 경계를 왼쪽으로 40픽셀 이동",
            "⌘⌃←",
            Command::Resize(Direction::Left),
        ),
        (
            "칸 경계 오른쪽으로 이동",
            "가장 가까운 세로 경계를 오른쪽으로 40픽셀 이동",
            "⌘⌃→",
            Command::Resize(Direction::Right),
        ),
        ("칸 경계 위로 이동", "가장 가까운 가로 경계를 위로 40픽셀 이동", "⌘⌃↑", Command::Resize(Direction::Up)),
        ("칸 경계 아래로 이동", "가장 가까운 가로 경계를 아래로 40픽셀 이동", "⌘⌃↓", Command::Resize(Direction::Down)),
        ("현재 칸 내용 바꾸기", "현재 칸에 열 CLI, 탭, 파일 다시 고르기", "", Command::Replace),
        ("현재 칸 닫기", "칸을 닫고 탭과 실행은 유지", "", Command::Close),
        ("분할 모두 닫기", "현재 칸만 남기고 모든 탭과 실행은 유지", "", Command::CloseAll),
    ];
    entries
        .into_iter()
        .map(|(title, sub, hint, command)| Entry {
            title: title.into(),
            sub: sub.into(),
            mark: Mark::Icon(super::panes::command_icon(command)),
            hint,
            action: Action::Pane(command),
        })
        .collect()
}

fn entries(app: &mut App) -> Vec<Entry> {
    let mut v = commands(app);
    if let Some(project) = app.ui.selected_project
        && let Some(notes) = crate::views::notes::project_list(app, project).data
    {
        for note in notes.iter() {
            v.push(Entry {
                title: format!("노트: {}", note.title),
                sub: "프로젝트 노트".into(),
                mark: Mark::Icon(icons::FILE_TEXT),
                hint: "노트",
                action: Action::Note(note.id),
            });
        }
    }
    let (Some(projects), Some(workspaces)) = (data::projects(app).data, data::workspaces(app).data) else { return v };
    let visible: Vec<_> = data::visible_projects(&projects).collect();
    for p in &visible {
        v.push(Entry {
            title: p.name.clone(),
            sub: data::tilde(&p.root),
            mark: Mark::Icon(icons::FOLDER),
            hint: "프로젝트",
            action: Action::Project(p.id),
        });
    }
    for w in workspaces.iter().filter(|w| visible.iter().any(|p| p.id == w.project_id)) {
        let pname = data::project_of(&projects, w.project_id).map(|p| p.name.as_str()).unwrap_or("");
        let sub = match &w.branch {
            Some(b) => format!("{} · {b}", data::tilde(&w.path)),
            None => data::tilde(&w.path),
        };
        v.push(Entry {
            title: format!("{pname} / {}", w.name),
            sub,
            mark: Mark::Icon(if w.kind == runwick_core::api::projects::WorkspaceKind::Worktree {
                icons::GIT_BRANCH
            } else {
                icons::FOLDER_OPEN
            }),
            hint: "작업 공간",
            action: Action::Workspace(w.project_id, data::ws_key(w)),
        });
    }
    if let Some(sessions) = data::all_sessions(app, HostKey::Local).data {
        for s in sessions.iter().filter(|s| !s.session.archived) {
            let Some(w) = workspaces.iter().find(|w| w.id == s.session.workspace_id) else { continue };
            let pname = data::project_of(&projects, w.project_id).map(|p| p.name.as_str()).unwrap_or("");
            let live = data::live_of(app, HostKey::Local, s);
            let st = data::status(&s.session, live.as_ref());
            v.push(Entry {
                title: s.session.title.clone(),
                sub: format!("{pname} / {} · {} · {}", w.name, s.session.tool.label(), st.label),
                mark: Mark::Tool(s.session.tool),
                hint: "세션",
                action: Action::Session {
                    project: w.project_id,
                    ws: data::ws_key(w),
                    session: s.session.id,
                    hidden: s.session.hidden,
                    worker: s.session.parent_id.is_some(),
                },
            });
        }
    }
    v
}

pub fn show(app: &mut App, ctx: &egui::Context) {
    if !app.ui.palette_open {
        return;
    }
    let all = entries(app);
    let q = app.shell.palette.query.trim().to_string();
    let mut ranked: Vec<(i32, usize)> = all
        .iter()
        .enumerate()
        .filter_map(|(i, e)| {
            let s = fuzzy(&q, &e.title).map(|s| s + 20).or_else(|| fuzzy(&q, &e.sub));
            s.map(|s| (s, i))
        })
        .collect();
    if !q.is_empty() {
        ranked.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    }
    ranked.truncate(60);
    let n = ranked.len();
    let st = &mut app.shell.palette;
    if st.sel >= n {
        st.sel = n.saturating_sub(1);
    }
    let composing = app.shell.keys.composing;
    let (down, up, enter) = if composing {
        (false, false, false)
    } else {
        ctx.input_mut(|i| {
            (
                i.consume_key(egui::Modifiers::NONE, Key::ArrowDown),
                i.consume_key(egui::Modifiers::NONE, Key::ArrowUp),
                i.consume_key(egui::Modifiers::NONE, Key::Enter),
            )
        })
    };
    if down && n > 0 {
        st.sel = (st.sel + 1) % n;
        st.scroll_to_sel = true;
    }
    if up && n > 0 {
        st.sel = (st.sel + n - 1) % n;
        st.scroll_to_sel = true;
    }
    let mut run = enter.then_some(st.sel).filter(|_| n > 0);
    let width = 620.0_f32.min(ctx.content_rect().width() - 32.0);
    let area = egui::Modal::default_area(egui::Id::unique("palette"))
        .anchor(Align2::CENTER_TOP, Vec2::new(0.0, size::TITLEBAR + 12.0));
    let frame = egui::Frame::new()
        .fill(c::PANEL_2)
        .stroke(egui::Stroke::new(1.0, c::LINE_STRONG))
        .corner_radius(CornerRadius::same(size::RADIUS_LG))
        .inner_margin(egui::Margin::same(8))
        .shadow(egui::epaint::Shadow {
            offset: [0, 18],
            blur: 56,
            spread: 0,
            color: egui::Color32::from_black_alpha(130),
        });
    let resp = egui::Modal::new(egui::Id::unique("palette"))
        .area(area)
        .backdrop_color(egui::Color32::from_black_alpha(90))
        .frame(frame)
        .show(ctx, |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing = Vec2::new(0.0, 2.0);
            let st = &mut app.shell.palette;
            let id = ui.scope_id().with("palette-input");
            let field = ui
                .scope(|ui| {
                    ui.set_height(36.0);
                    theme::search_field(ui, &mut st.query, "프로젝트, 작업 공간, 세션, 명령 검색", id, 36.0)
                })
                .inner;
            field.widget_info(|| egui::WidgetInfo::labeled(egui::Role::SearchInput, true, "명령 검색"));
            if st.focus {
                field.request_focus();
                st.focus = false;
            }
            if field.changed() {
                st.sel = 0;
            }
            ui.add_space(6.0);
            if n == 0 {
                ui.add_space(8.0);
                ui.label(RichText::new(format!("‘{q}’와 맞는 항목이 없어요")).font(font(12.5)).color(c::TEXT_3));
                ui.add_space(8.0);
                return;
            }
            let sel = st.sel;
            let scroll = std::mem::take(&mut st.scroll_to_sel);
            egui::ScrollArea::vertical().max_height(420.0).auto_shrink([false, true]).show(ui, |ui| {
                for (row, (_, idx)) in ranked.iter().enumerate() {
                    let e = &all[*idx];
                    let w = ui.available_width();
                    let (r, resp) = ui.allocate_exact_size(Vec2::new(w, 44.0), Sense::click());
                    let label = format!("{} — {}", e.title, e.sub);
                    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::ListItem, true, row == sel, &label));
                    if resp.hovered() && ui.input(|i| i.pointer.delta() != Vec2::ZERO) {
                        app.shell.palette.sel = row;
                    }
                    let on = row == app.shell.palette.sel;
                    if on {
                        ui.painter().rect_filled(r, CornerRadius::same(7), c::CONTROL);
                        if scroll {
                            ui.scroll_to_rect(r, None);
                        }
                    }
                    let badge = Rect::from_center_size(Pos2::new(r.left() + 22.0, r.center().y), Vec2::splat(24.0));
                    match e.mark {
                        Mark::Tool(tool) => theme::paint_tool_badge(ui.painter(), badge, tool, c::CONTROL_HOVER),
                        Mark::Icon(g) => {
                            ui.painter().rect_filled(
                                badge,
                                CornerRadius::same(5),
                                if on { c::CONTROL_HOVER } else { c::ROW },
                            );
                            ui.painter().text(badge.center(), Align2::CENTER_CENTER, g, icon_font(13.0), c::TEXT);
                        }
                    }
                    let hint_w =
                        if e.hint.is_empty() { 0.0 } else { widgets::text_width(ui, e.hint, font(11.5)) + 22.0 };
                    let tr = Rect::from_min_max(
                        Pos2::new(badge.right() + 12.0, r.top() + 5.0),
                        Pos2::new(r.right() - hint_w - 8.0, r.top() + 23.0),
                    );
                    widgets::paint_clipped(ui, tr, &e.title, medium(13.0), c::TEXT_STRONG, true);
                    let sr = Rect::from_min_max(
                        Pos2::new(badge.right() + 12.0, r.top() + 23.0),
                        Pos2::new(r.right() - hint_w - 8.0, r.top() + 39.0),
                    );
                    widgets::paint_clipped(ui, sr, &e.sub, font(12.0), c::TEXT_3, true);
                    if !e.hint.is_empty() {
                        let f = font(11.5);
                        ui.painter().text(
                            Pos2::new(r.right() - 12.0, r.center().y),
                            Align2::RIGHT_CENTER,
                            e.hint,
                            f,
                            c::TEXT_3,
                        );
                    }
                    if resp.clicked() {
                        run = Some(row);
                    }
                }
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                ui.add_space(6.0);
                for t in ["↑↓ 이동", "Enter 열기", "Esc 닫기"] {
                    ui.label(RichText::new(t).font(font(11.5)).color(c::TEXT_OFF));
                }
            });
        });
    if let Some((_, idx)) = run.and_then(|row| ranked.get(row)) {
        let action = all[*idx].action.clone();
        close(app, ctx);
        perform(app, action);
        return;
    }
    if resp.should_close() {
        close(app, ctx);
    }
}

fn perform(app: &mut App, a: Action) {
    match a {
        Action::NewNote => crate::views::notes::create(app),
        Action::Memo => actions::toggle_right(app, RightPanel::Memo),
        Action::Assistant => crate::views::assistant::toggle(app),
        Action::Note(id) => crate::views::notes::open(app, id),
        Action::NewSession => actions::new_session(app),
        Action::OpenFolder => actions::open_folder_dialog(app),
        Action::NewProject => super::new_project::open(app),
        Action::Import => super::import::open(app),
        Action::Settings => actions::open_settings(app, None),
        Action::History => {
            app.ui.page = crate::state::Page::Work;
            app.ui.show_panel_root(RightPanel::History, None);
        }
        Action::Activity => {
            app.ui.page = crate::state::Page::Work;
            app.ui.show_panel_root(RightPanel::Activity, None);
        }
        Action::Timeline => actions::open_center_tab(app, TabKind::Timeline { project: app.ui.selected_project }),
        Action::Gather => super::gather::open(app),
        Action::SplitWork => match app.ui.selected_ws {
            Some(ws) => app.ui.modal = Some(Modal::SplitWork { ws }),
            None => app.toast_info("먼저 작업 공간을 고르세요"),
        },
        Action::Quit => app.ui.modal = Some(Modal::Quit),
        Action::ToggleSidebar => app.ui.sidebar_collapsed = !app.ui.sidebar_collapsed,
        Action::Pane(command) => {
            app.ui.page = crate::state::Page::Work;
            panes::perform(app, command);
        }
        Action::Files => {
            app.ui.sidebar_mode = SidebarMode::Files;
            app.ui.sidebar_collapsed = false;
        }
        Action::Project(p) => actions::select_project(app, p),
        Action::Workspace(p, ws) => actions::select_workspace(app, p, ws),
        Action::Session { project, ws, session, hidden, worker } => {
            if worker {
                app.ui.page = crate::state::Page::Work;
                crate::views::collab::open_worker(app, ws.host, session);
            } else {
                actions::open_session(app, project, ws, session, hidden);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fuzzy;
    use super::{Action, commands, perform};
    use crate::App;
    use crate::state::Modal;

    #[test]
    fn new_project_is_a_command_that_opens_its_dialog() {
        let mut app = App::offline(&egui::Context::default());
        let list = commands(&app);
        let at = |t: &str| list.iter().position(|e| e.title == t).unwrap();
        assert_eq!(at("새 프로젝트"), at("폴더 열기") + 1);
        let e = list.into_iter().find(|e| e.title == "새 프로젝트").unwrap();
        assert!(matches!(e.action, Action::NewProject));
        perform(&mut app, e.action);
        assert_eq!(app.ui.modal, Some(Modal::NewProject));
    }

    #[test]
    fn fuzzy_matches_in_order_and_prefers_word_starts() {
        assert!(fuzzy("pa", "payments-api").is_some());
        assert!(fuzzy("api", "payments-api").is_some());
        assert!(fuzzy("xyz", "payments-api").is_none());
        assert!(fuzzy("정산", "사내 정산 리포트 자동화").is_some());
        let start = fuzzy("set", "설정 settings").unwrap();
        let mid = fuzzy("set", "reset").unwrap();
        assert!(start > mid, "{start} vs {mid}");
        assert_eq!(fuzzy("", "anything"), Some(0));
    }
}
