use super::super::tests::request;
use super::*;
use crate::state::{RightPanel, WsKey};
use crate::views::conversation::tests::run;
use egui::{Event, PointerButton, Pos2, Shape};
use runwick_core::api::collab::{CollabOverview, CollabSettings, Overview, RequestView, SplitAsk};
use runwick_core::api::sessions::{SessionQuery, SessionsGet, SessionsList, Tool};

const HOST: HostKey = HostKey::Local;

struct Fixture {
    ctx: egui::Context,
    app: App,
    parent: SessionId,
    ws: WsKey,
}

impl Fixture {
    fn new() -> Self {
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        let mut app = App::offline(&ctx);
        let parent = run(&mut app, Tool::Claude, None, false, false);
        let ws = WsKey { host: HOST, id: parent };
        app.ui.selected_ws = Some(ws);
        app.ui.open_tab(ws, TabKind::Terminal { host: HOST, session: parent });
        let mut f = Self { ctx, app, parent, ws };
        f.sessions(&[]);
        f.overview(&[], vec![]);
        f
    }

    fn worker(&mut self, asks: bool) -> SessionId {
        run(&mut self.app, Tool::Claude, Some(self.parent), asks, false)
    }

    fn sessions(&mut self, workers: &[SessionId]) {
        let all = [&[self.parent], workers].concat();
        let get = |id: &Uuid| (*self.app.hub.query::<SessionsGet>(HOST, &ById { id: *id }).data.unwrap()).clone();
        let list = all.iter().map(get).collect();
        self.app.hub.seed::<SessionsList>(HOST, &SessionQuery { include_hidden: true, ..Default::default() }, list);
    }

    fn requests(&mut self, given: &[(SessionId, &str, ReqStatus)]) -> Vec<Uuid> {
        let list: Vec<Request> = given
            .iter()
            .map(|(worker, title, status)| Request {
                worker_id: *worker,
                parent_id: Some(self.parent),
                title: (*title).into(),
                reason: None,
                ..request(*status)
            })
            .collect();
        for r in &list {
            let view = RequestView {
                request: r.clone(),
                folder_exists: true,
                worker_cwd: "/fixture".into(),
                checks_stale: false,
                answer: Some(format!("answer of {}", r.title)),
                answer_from: None,
            };
            self.app.hub.seed::<CollabGet>(HOST, &ById { id: r.id }, view);
        }
        let ids = list.iter().map(|r| r.id).collect();
        let query = RequestQuery { parent_id: Some(self.parent), activity: true, limit: 300, ..Default::default() };
        self.app.hub.seed::<CollabList>(HOST, &query, list);
        ids
    }

    fn overview(&mut self, direct: &[SessionId], split_asks: Vec<SplitAsk>) {
        let overview = Overview {
            settings: CollabSettings::default(),
            assigned: 0,
            observed_busy: 0,
            in_use: 0,
            held_parents: vec![],
            direct_workers: direct.to_vec(),
            split_asks,
        };
        self.app.hub.seed::<CollabOverview>(HOST, &(), overview);
    }

    /// Draws the panel and returns the texts on it.
    fn frame(&mut self, events: Vec<Event>) -> Vec<(String, Pos2)> {
        let app = &mut self.app;
        let screen_rect = Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(560.0, 700.0)));
        let mut out = self.ctx.run_ui(egui::RawInput { screen_rect, events, ..Default::default() }, |ui| {
            crate::views::show_right_panel(app, ui, &RightPanel::Workers);
        });
        out.textures_delta.clear();
        let texts = out.shapes.iter().filter_map(|s| match &s.shape {
            Shape::Text(t) => Some((t.galley.text().to_string(), t.pos + t.galley.size() / 2.0)),
            _ => None,
        });
        texts.collect()
    }

    fn click(&mut self, text: &str) {
        let shown = self.frame(vec![]);
        let pos = shown.iter().find(|(t, _)| t == text).unwrap_or_else(|| panic!("no {text:?} in {shown:?}")).1;
        let button = |pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        self.frame(vec![Event::PointerMoved(pos)]);
        self.frame(vec![button(true)]);
        self.frame(vec![button(false)]);
    }

    fn detail(&self) -> PanelDetail {
        self.app.ui.panel().unwrap().current().unwrap().detail.clone()
    }

    fn shows(&mut self, text: &str) -> bool {
        self.frame(vec![]).iter().any(|(t, _)| t.contains(text))
    }

    fn height_of(&mut self, text: &str) -> f32 {
        self.frame(vec![]).iter().find(|(t, _)| t.contains(text)).unwrap().1.y
    }

    /// A terminal that takes keys was drawn.
    fn takes_keys(&mut self) -> bool {
        self.app.terms = Default::default();
        self.frame(vec![]);
        crate::terminal::last_area(&self.app).is_some()
    }
}

fn worker(session: SessionId, face: WorkerFace) -> PanelDetail {
    PanelDetail::Worker { host: HOST, session, face: Some(face) }
}

#[test]
fn a_worker_opens_on_its_dialogue_and_a_finished_one_on_its_result() {
    let mut f = Fixture::new();
    let (works, done) = (f.worker(false), f.worker(false));
    f.sessions(&[works, done]);
    let ids = f.requests(&[(works, "fix api", ReqStatus::Running), (done, "write tests", ReqStatus::Done)]);
    open(&mut f.app, HOST, works, None);
    f.frame(vec![]);
    assert_eq!(f.detail(), worker(works, WorkerFace::Talk));
    f.click("write tests");
    f.frame(vec![]);
    let result = PanelDetail::Result { host: HOST, request: ids[1] };
    assert_eq!(f.detail(), result);
    assert!(f.shows("answer of write tests") && f.shows("fix api"), "the tabs stay above a result");
    // The person's choice of a face is kept, also for finished work.
    f.click("화면");
    assert_eq!(f.detail(), worker(done, WorkerFace::Screen));
    f.frame(vec![]);
    assert_eq!(f.detail(), worker(done, WorkerFace::Screen));
    f.click("결과");
    assert_eq!(f.detail(), result);
    f.app.ui.back_panel();
    assert!(f.app.ui.panel().unwrap().current().is_none(), "one step back");
}

#[test]
fn only_a_direct_conversation_takes_keys_and_not_while_the_center_shows_the_worker() {
    let mut f = Fixture::new();
    let w = f.worker(false);
    f.sessions(&[w]);
    f.requests(&[(w, "fix api", ReqStatus::Running)]);
    for face in [WorkerFace::Talk, WorkerFace::Screen] {
        f.overview(&[], vec![]);
        open(&mut f.app, HOST, w, Some(face));
        assert!(!f.takes_keys(), "{face:?}");
        f.overview(&[w], vec![]);
        assert!(f.takes_keys(), "{face:?}");
        assert!(f.shows("직접 대화 중"));
        assert!(f.height_of("직접 대화 중") < 180.0, "{face:?}: one line below the head");
    }
    f.app.ui.open_tab(f.ws, TabKind::Terminal { host: HOST, session: w });
    open(&mut f.app, HOST, w, Some(WorkerFace::Screen));
    assert!(!f.takes_keys());
    assert!(f.shows("가운데 탭에 열려 있어"));
}

#[test]
fn a_question_of_the_worker_and_a_request_for_a_folder_are_shown() {
    let mut f = Fixture::new();
    let w = f.worker(true);
    f.sessions(&[w]);
    f.requests(&[(w, "fix api", ReqStatus::Running)]);
    open(&mut f.app, HOST, w, None);
    assert!(f.shows("직접 답하기") && !f.shows("분리 허용"));
    let ask = SplitAsk {
        id: Uuid::new_v4(),
        parent_id: f.parent,
        branch: "feat/apart".into(),
        title: "docs".into(),
        created_at: runwick_core::now(),
    };
    f.overview(&[], vec![ask]);
    assert!(f.shows("분리 허용") && f.shows("feat/apart"));
    assert!(f.height_of("직접 답하기") < 240.0, "both questions take one line each");
}

#[test]
fn the_drawer_opens_by_itself_only_for_new_work_and_only_if_the_person_left_it_open() {
    let mut f = Fixture::new();
    let old = f.worker(false);
    f.sessions(&[old]);
    watch(&mut f.app, true);
    assert_eq!(f.app.ui.right, None, "work that was already there");
    let narrow = f.worker(false);
    f.sessions(&[old, narrow]);
    watch(&mut f.app, false);
    watch(&mut f.app, true);
    assert_eq!(f.app.ui.right, None, "it would cover the conversation");
    let new = f.worker(false);
    f.sessions(&[old, narrow, new]);
    watch(&mut f.app, true);
    assert!(f.app.ui.shows_worker());
    assert_eq!(f.detail(), PanelDetail::Worker { host: HOST, session: new, face: None });
    // Another tab of the panel stays when more work is given away.
    f.app.ui.show_panel_root(RightPanel::Memo, None);
    let more = f.worker(false);
    f.sessions(&[old, narrow, new, more]);
    watch(&mut f.app, true);
    assert_eq!(f.app.ui.right, Some(RightPanel::Memo));

    open(&mut f.app, HOST, new, None);
    closing(&mut f.app);
    f.app.ui.right = None;
    let last = f.worker(false);
    f.sessions(&[old, narrow, new, more, last]);
    watch(&mut f.app, true);
    assert_eq!(f.app.ui.right, None, "the person closed it");
}

#[test]
fn a_press_in_the_drawer_gives_the_keyboard_to_the_direct_conversation() {
    let mut f = Fixture::new();
    let w = f.worker(false);
    f.sessions(&[w]);
    f.requests(&[(w, "fix api", ReqStatus::Running)]);
    let elsewhere = egui::Id::unique("the original conversation");
    let focus = |f: &Fixture| f.ctx.memory(|m| m.focused());
    f.overview(&[w], vec![]);
    open(&mut f.app, HOST, w, Some(WorkerFace::Talk));
    for face in ["화면", "대화"] {
        f.ctx.memory_mut(|m| m.request_focus(elsewhere));
        f.click(face);
        f.frame(vec![]);
        assert!(focus(&f).is_some_and(|id| id != elsewhere), "{face}");
    }
    // Only looking takes nothing.
    f.overview(&[], vec![]);
    f.frame(vec![]);
    f.click("화면");
    f.frame(vec![]);
    assert_eq!(focus(&f), None);
}

#[test]
fn room_is_what_the_saved_width_leaves() {
    let mut f = Fixture::new();
    assert!(f.app.ui.worker_fits(1236.0));
    f.app.ui.worker_width = 900.0;
    assert!(!f.app.ui.worker_fits(1236.0), "336 are left");
}

#[test]
fn a_request_for_a_folder_is_told_when_its_conversation_is_not_on_screen() {
    let mut f = Fixture::new();
    let ask = |parent_id| SplitAsk {
        id: Uuid::new_v4(),
        parent_id,
        branch: "b".into(),
        title: "docs".into(),
        created_at: runwick_core::now(),
    };
    let seen = ask(f.parent);
    f.overview(&[], vec![seen.clone()]);
    split_ask::tell(&mut f.app);
    assert_eq!(f.app.toasts.len(), 0, "it is above the session bar");
    f.app.ui.page = Page::Settings;
    let hidden = ask(f.parent);
    f.overview(&[], vec![seen, hidden]);
    split_ask::tell(&mut f.app);
    split_ask::tell(&mut f.app);
    assert_eq!(f.app.toasts.len(), 1, "once");
}
