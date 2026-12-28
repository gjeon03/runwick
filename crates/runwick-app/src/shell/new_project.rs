//! 새 프로젝트: make a new folder (by default a git repository with one empty commit) and add it
//! as a project, through the host's `projects.create`.

use super::modal::{dialog, dialog_title};
use super::{actions, data};
use crate::App;
use crate::client::HostKey;
use crate::state::Modal;
use crate::theme::{self, c, font, medium, ty};
use egui::{CornerRadius, RichText, Vec2};
use runwick_core::api::projects::{
    CreateFolder, Created, Project, ProjectGroupsList, ProjectKind, ProjectsCreate, folder_name_problem,
};
use runwick_core::rpc::{RpcError, codes};
use std::path::{Path, PathBuf};
use uuid::Uuid;

const TAKEN: &str = "이미 있는 폴더예요. 폴더 열기로 추가해 주세요";
const OLD_HOST: &str = "실행 관리자가 이전 버전이에요. 업데이트 적용 후 다시 만들어 주세요";
const INSIDE_REPOSITORY: &str =
    "이 위치는 git 저장소 안이에요. git을 끄면 새 프로젝트가 아니라 그 저장소의 일부로 추가될 수 있어요";

/// A caution that does not block 만들기: with git off, a folder inside a repository is registered
/// as part of that repository (as 폴더 열기 does), not as a project of its own.
fn notice(st: &State) -> Option<&'static str> {
    if st.git {
        return None;
    }
    let parent = st.parent.as_deref()?;
    parent.ancestors().any(|a| a.join(".git").exists()).then_some(INSIDE_REPOSITORY)
}

/// Enter and Escape while an input method is composing belong to the composition.
fn requests(composing: bool, enter: bool, close: bool) -> (bool, bool) {
    (!composing && enter, !composing && close)
}

#[derive(Default)]
pub struct State {
    name: String,
    /// Where the folder goes; set from [`default_parent`] each time the dialog opens, or by 변경….
    parent: Option<PathBuf>,
    git: bool,
    /// A request is out: 만들기 waits for its answer.
    busy: bool,
    /// The host's refusal of the last request.
    error: Option<String>,
    focus: bool,
    /// The group the project is added to.
    group: Option<Uuid>,
}

/// Open the dialog with an empty name, git on, and the place of the last opened project.
pub fn open(app: &mut App, group: Option<Uuid>) {
    let st = &mut app.shell.new_project;
    st.name.clear();
    st.parent = None;
    st.git = true;
    st.busy = false;
    st.error = None;
    st.focus = true;
    st.group = group;
    app.ui.modal = Some(Modal::NewProject);
}

/// The folder that holds the most recently opened project of this computer, else `home`.
pub fn default_parent(projects: &[Project], home: &Path) -> PathBuf {
    projects
        .iter()
        .filter(|p| p.kind == ProjectKind::Normal && !p.remote_only && !p.archived && p.root_exists)
        .max_by_key(|p| p.last_opened_at.unwrap_or(p.created_at))
        .and_then(|p| Path::new(&p.root).parent().map(Path::to_path_buf))
        .unwrap_or_else(|| home.to_path_buf())
}

fn target(st: &State) -> Option<PathBuf> {
    st.parent.as_ref().map(|p| p.join(st.name.trim()))
}

/// Why 만들기 cannot go ahead with what is typed now.
fn problem(st: &State) -> Option<String> {
    if let Some(p) = folder_name_problem(&st.name) {
        return Some(p.into());
    }
    match std::fs::symlink_metadata(target(st)?) {
        Ok(m) if m.is_dir() => Some(TAKEN.into()),
        Ok(_) => Some("같은 이름의 파일이 있어요".into()),
        Err(_) => None,
    }
}

/// Ask the host to make the project. False when nothing was sent (busy, or a problem).
fn submit(app: &mut App) -> bool {
    let st = &mut app.shell.new_project;
    let Some(parent) = st.parent.clone() else { return false };
    if st.busy || problem(st).is_some() {
        return false;
    }
    st.busy = true;
    st.error = None;
    let p = CreateFolder { parent: parent.to_string_lossy().into(), name: st.name.trim().into(), git: st.git };
    app.hub.call::<ProjectsCreate>(HostKey::Local, p, finish);
    true
}

fn finish(app: &mut App, res: Result<Created, RpcError>) {
    app.shell.new_project.busy = false;
    let open = app.ui.modal == Some(Modal::NewProject);
    match res {
        Ok(made) => {
            if open {
                app.ui.modal = None;
            }
            actions::select_opened(app, &made.opened);
            let group = app.shell.new_project.group;
            super::sidebar::join_group(app, &made.opened.project, group);
            if !made.opened.created {
                // The new folder belongs to a project Runwick knew (it is inside its repository).
                app.toast_info(&format!("새 폴더를 {} 프로젝트에 추가했어요", made.opened.project.name));
            }
            if let Some(note) = made.note {
                app.toast_info(&format!("프로젝트를 만들었어요. {note}"));
            }
        }
        Err(e) => {
            let msg = if e.code == codes::UNKNOWN_METHOD { OLD_HOST.to_string() } else { e.message };
            if open {
                app.shell.new_project.error = Some(msg);
            } else {
                app.toast_error(&msg);
            }
        }
    }
}

/// Draw the dialog; false when it should close.
pub fn show(app: &mut App, ctx: &egui::Context) -> bool {
    if app.shell.new_project.parent.is_none() {
        let q = data::projects(app);
        if q.data.is_none() && q.is_first_load() {
            return true;
        }
        let list = q.data.map(|l| l.to_vec()).unwrap_or_default();
        app.shell.new_project.parent = Some(default_parent(&list, &runwick_core::paths::user_home()));
    }
    let groups = app.hub.query::<ProjectGroupsList>(HostKey::Local, &()).data;
    let groups = groups.as_deref().map(Vec::as_slice).unwrap_or_default();
    let (mut create, mut enter, mut cancel, mut pick) = (false, false, false, false);
    let composing = app.shell.keys.composing;
    let st = &mut app.shell.new_project;
    let focus = std::mem::take(&mut st.focus);
    let blocked = problem(st);
    let shown = st.error.clone().or_else(|| blocked.clone().filter(|_| !st.name.trim().is_empty()));
    let ready = !st.busy && blocked.is_none();
    let ((), close) = dialog(ctx, "new-project", 440.0, |ui| {
        dialog_title(ui, "새 프로젝트", Some("새 폴더를 만들고 프로젝트로 추가해요."));
        ui.label(RichText::new("이름").font(medium(12.5)).color(c::text_2()));
        let te = ui.add(
            egui::TextEdit::singleline(&mut st.name)
                .hint_text("new-project")
                .desired_width(f32::INFINITY)
                .margin(egui::Margin::symmetric(10, 7)),
        );
        if focus {
            te.request_focus();
        }
        if te.changed() {
            st.error = None;
        }
        if te.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            enter = true;
        }
        ui.add_space(2.0);
        ui.label(RichText::new("위치").font(medium(12.5)).color(c::text_2()));
        ui.horizontal(|ui| {
            const BUTTON: f32 = 64.0;
            // Reads like the name field and fills the row up to the button.
            let place = st.parent.as_deref().map(|p| data::tilde(&p.to_string_lossy())).unwrap_or_default();
            let field = ui.available_width() - BUTTON - ui.spacing().item_spacing.x;
            egui::Frame::new()
                .fill(c::row())
                .corner_radius(CornerRadius::same(4))
                .inner_margin(egui::Margin::symmetric(10, 7))
                .show(ui, |ui| {
                    ui.set_width(field - 20.0);
                    ui.add(egui::Label::new(RichText::new(place).font(font(ty::BODY)).color(c::text())).truncate());
                });
            let change = egui::Button::new(RichText::new("변경…").font(medium(ty::BODY)).color(c::text()))
                .fill(c::control())
                .corner_radius(CornerRadius::same(theme::size::RADIUS_SM + 1))
                .min_size(Vec2::new(BUTTON, 30.0));
            if ui.add(change).clicked() {
                pick = true;
            }
        });
        if let Some(t) = target(st).filter(|_| !st.name.trim().is_empty()) {
            let line = format!("만들 폴더: {}", data::tilde(&t.to_string_lossy()));
            ui.add(egui::Label::new(RichText::new(line).font(font(ty::SMALL)).color(c::text_3())).truncate());
        }
        if !groups.is_empty() {
            ui.horizontal(|ui| {
                ui.label(RichText::new("그룹").font(medium(12.5)).color(c::text_2()));
                let name = |id| groups.iter().find(|g| Some(g.id) == id).map_or("그룹 없음", |g| g.name.as_str());
                egui::ComboBox::from_id_salt("new-project-group").selected_text(name(st.group)).show_ui(ui, |ui| {
                    ui.selectable_value(&mut st.group, None, "그룹 없음");
                    for g in groups {
                        ui.selectable_value(&mut st.group, Some(g.id), &g.name);
                    }
                });
            });
        }
        ui.checkbox(&mut st.git, RichText::new("git 저장소로 시작 (빈 첫 커밋 포함)").font(font(12.5)));
        if let Some(n) = notice(st) {
            ui.add(egui::Label::new(RichText::new(n).font(font(ty::SMALL)).color(c::yellow())).wrap());
        }
        if let Some(msg) = &shown {
            ui.add(egui::Label::new(RichText::new(msg).font(font(ty::SMALL)).color(c::rose())).wrap());
        }
        ui.add_space(6.0);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let label = if st.busy { "만드는 중…" } else { "만들기" };
            let b = ui.add_enabled(
                ready,
                egui::Button::new(RichText::new(label).font(medium(ty::BODY)).color(c::on_ember()))
                    .fill(c::ember())
                    .corner_radius(CornerRadius::same(6))
                    .min_size(Vec2::new(64.0, 30.0)),
            );
            if b.clicked() {
                create = true;
            }
            if theme::secondary_button(ui, "취소").clicked() {
                cancel = true;
            }
        });
    });
    if pick {
        let mut d = rfd::FileDialog::new().set_title("새 프로젝트 위치").set_can_create_directories(true);
        if let Some(p) = &app.shell.new_project.parent {
            d = d.set_directory(p);
        }
        if let Some(dir) = d.pick_folder() {
            app.shell.new_project.parent = Some(dir);
            app.shell.new_project.error = None;
        }
    }
    let (enter, close) = requests(composing, enter, close);
    if create || enter {
        submit(app);
    }
    !(close || cancel)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::HostKey;
    use crate::state::{Modal, WsKey};
    use runwick_core::api::projects::{Opened, Project, ProjectKind, Workspace, WorkspaceKind};
    use runwick_core::rpc::{RpcError, codes};
    use std::path::{Path, PathBuf};
    use uuid::Uuid;

    fn project(root: &str, opened_mins_ago: i64) -> Project {
        Project {
            id: Uuid::new_v4(),
            name: root.rsplit('/').next().unwrap().into(),
            root: root.into(),
            is_git: true,
            favorite: false,
            archived: false,
            created_at: runwick_core::now() - chrono::Duration::days(30),
            last_opened_at: Some(runwick_core::now() - chrono::Duration::minutes(opened_mins_ago)),
            root_exists: true,
            remote_url: None,
            order_index: 0,
            group_id: None,
            remote_only: false,
            kind: ProjectKind::Normal,
        }
    }

    fn created() -> Created {
        let p = project("/x/new-api", 0);
        let workspace = Workspace {
            id: Uuid::new_v4(),
            project_id: p.id,
            name: "기본 공간".into(),
            path: p.root.clone(),
            kind: WorkspaceKind::Default,
            branch: Some("main".into()),
            base_ref: None,
            archived: false,
            created_at: runwick_core::now(),
            last_used_at: None,
            path_exists: true,
            remote: None,
        };
        Created { opened: Opened { project: p, workspace, created: true }, note: None }
    }

    /// An empty folder of the test's own, removed at the end.
    struct Folder(PathBuf);
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn folder() -> Folder {
        let p = std::env::temp_dir().join(format!("runwick-new-project-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&p).unwrap();
        Folder(p)
    }

    #[test]
    fn the_location_starts_where_the_last_opened_project_lives() {
        let home = Path::new("/Users/me");
        let older = project("/w/a", 30);
        let newest = project("/x/b", 10);
        let mut remote = project("/r/c", 1);
        remote.remote_only = true;
        let mut archived = project("/z/d", 1);
        archived.archived = true;
        let mut gone = project("/g/e", 1);
        gone.root_exists = false;
        let mut assistant = project("/Users/me/.runwick/assistant", 0);
        assistant.kind = ProjectKind::Assistant;
        let list = [older, newest, remote, archived, gone, assistant];
        assert_eq!(default_parent(&list, home), PathBuf::from("/x"));
        assert_eq!(default_parent(&[], home), home);
    }

    #[test]
    fn a_created_project_closes_the_dialog_and_is_selected() {
        let mut app = App::offline(&egui::Context::default());
        open(&mut app, None);
        assert_eq!(app.ui.modal, Some(Modal::NewProject));
        let made = created();
        let ws = WsKey { host: HostKey::Local, id: made.opened.workspace.id };
        finish(&mut app, Ok(made));
        assert_eq!(app.ui.modal, None);
        assert_eq!(app.ui.selected_ws, Some(ws));
    }

    #[test]
    fn a_refusal_stays_in_the_dialog() {
        let mut app = App::offline(&egui::Context::default());
        open(&mut app, None);
        app.shell.new_project.busy = true;
        finish(&mut app, Err(RpcError::invalid("이미 있는 폴더예요. 폴더 열기로 추가해 주세요")));
        assert_eq!(app.ui.modal, Some(Modal::NewProject));
        assert_eq!(app.shell.new_project.error.as_deref(), Some("이미 있는 폴더예요. 폴더 열기로 추가해 주세요"));
        assert!(!app.shell.new_project.busy);
    }

    #[test]
    fn an_old_host_asks_for_the_update() {
        let mut app = App::offline(&egui::Context::default());
        open(&mut app, None);
        finish(&mut app, Err(RpcError::new(codes::UNKNOWN_METHOD, "unknown method: projects.create")));
        assert_eq!(
            app.shell.new_project.error.as_deref(),
            Some("실행 관리자가 이전 버전이에요. 업데이트 적용 후 다시 만들어 주세요")
        );
    }

    #[test]
    fn a_second_submit_while_busy_sends_nothing() {
        let dir = folder();
        let mut app = App::offline(&egui::Context::default());
        open(&mut app, None);
        app.shell.new_project.parent = Some(dir.0.clone());
        assert!(!submit(&mut app), "an empty name");
        app.shell.new_project.name = "new-api".into();
        assert!(submit(&mut app));
        assert!(app.shell.new_project.busy);
        assert!(!submit(&mut app));
    }

    #[test]
    fn a_taken_name_is_caught_before_asking() {
        let dir = folder();
        std::fs::create_dir(dir.0.join("taken")).unwrap();
        let mut app = App::offline(&egui::Context::default());
        open(&mut app, None);
        app.shell.new_project.parent = Some(dir.0.clone());
        app.shell.new_project.name = " taken ".into();
        assert_eq!(problem(&app.shell.new_project).as_deref(), Some("이미 있는 폴더예요. 폴더 열기로 추가해 주세요"));
        assert!(!submit(&mut app));
    }

    #[test]
    fn opening_again_starts_over_from_the_last_opened_project() {
        let mut app = App::offline(&egui::Context::default());
        open(&mut app, None);
        app.shell.new_project.name = "old".into();
        app.shell.new_project.parent = Some(PathBuf::from("/x"));
        app.shell.new_project.git = false;
        app.shell.new_project.error = Some("e".into());
        open(&mut app, None);
        let st = &app.shell.new_project;
        // No place yet: the dialog takes it from the projects list when it shows.
        assert_eq!((st.name.as_str(), st.parent.as_deref(), st.git, st.error.as_deref()), ("", None, true, None));
    }

    #[test]
    fn a_plain_folder_inside_a_repository_is_flagged() {
        let repo = folder();
        std::fs::create_dir_all(repo.0.join(".git")).unwrap();
        std::fs::create_dir_all(repo.0.join("packages")).unwrap();
        let plain = folder();
        let mut st = State { name: "web".into(), parent: Some(repo.0.join("packages")), ..Default::default() };
        assert_eq!(notice(&st), Some(INSIDE_REPOSITORY));
        st.git = true;
        assert_eq!(notice(&st), None, "with git on it becomes its own repository");
        st.git = false;
        st.parent = Some(plain.0.clone());
        assert_eq!(notice(&st), None);
    }

    #[test]
    fn joining_an_existing_project_says_so() {
        let mut app = App::offline(&egui::Context::default());
        open(&mut app, None);
        let mut made = created();
        made.opened.created = false;
        finish(&mut app, Ok(made));
        assert_eq!(app.toasts.last().map(|t| t.text.as_str()), Some("새 폴더를 new-api 프로젝트에 추가했어요"));
        assert_eq!(app.toasts.len(), 1);
    }

    #[test]
    fn composition_keeps_enter_and_escape() {
        // (composing, enter, close) -> (submit, close)
        assert_eq!(requests(true, true, false), (false, false));
        assert_eq!(requests(true, false, true), (false, false));
        assert_eq!(requests(false, true, false), (true, false));
        assert_eq!(requests(false, false, true), (false, true));
    }
}
