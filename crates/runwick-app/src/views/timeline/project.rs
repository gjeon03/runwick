//! One project: the resume card (last work with its three separate actions, own memo,
//! remaining items) and the project's days.

use super::{event_row, fmt, handover, kind_chips, retarget};
use crate::App;
use crate::client::HostKey;
use crate::shell::actions;
use crate::state::{TabId, WsKey};
use crate::theme::{self, Seg, c, font, medium, semibold, ty};
use chrono::Duration;
use egui::{CornerRadius, Margin, RichText, Vec2};
use runwick_core::api::projects::{ById, ProjectId};
use runwick_core::api::timeline::{
    NoteItem, Range, RangeQuery, Resume, SaveNote, TimelineRange, TimelineResume, TimelineSaveNote,
};

/// The remaining-item field.
#[derive(Default)]
pub struct NoteState {
    project: Option<ProjectId>,
    new_item: String,
}

const SPANS: [i64; 4] = [7, 14, 30, 60];

pub fn show(app: &mut App, ui: &mut egui::Ui, project: ProjectId, tab: TabId) {
    if app.feat.timeline.note.project != Some(project) {
        app.feat.timeline.note = NoteState { project: Some(project), ..Default::default() };
    }
    let resume = app.hub.query::<TimelineResume>(HostKey::Local, &ById { id: project });
    let span = if app.feat.timeline.span == 0 { 7 } else { app.feat.timeline.span };
    let today = fmt::today();
    let q = RangeQuery {
        from: today - Duration::days(span - 1),
        to: today,
        project_id: Some(project),
        utc_offset_min: fmt::utc_offset_min(),
    };
    let range = app.hub.query::<TimelineRange>(HostKey::Local, &q);
    egui::ScrollArea::vertical().id_salt(("timeline-project", tab)).auto_shrink([false, false]).show(ui, |ui| {
        let w = ui.available_width();
        let col = (w - 32.0).clamp(0.0, 880.0);
        let left = ((w - col) / 2.0).max(16.0);
        egui::Frame::new().inner_margin(Margin { left: left as i8, right: 0, top: 24, bottom: 28 }).show(ui, |ui| {
            ui.set_max_width(col);
            ui.set_min_width(col);
            ui.spacing_mut().item_spacing.y = 24.0;
            match (&resume.data, &resume.error) {
                (Some(r), _) => {
                    resume_card(app, ui, r);
                    if app.feat.timeline.handover.as_ref().is_some_and(|d| d.project == project) {
                        handover::show(app, ui, r);
                    }
                }
                (None, Some(e)) => {
                    theme::chip(ui, theme::Tone::Recover, "이어하기 정보를 읽지 못했어요");
                    ui.label(RichText::new(&e.message).font(font(ty::SMALL)).color(c::text_2()));
                }
                (None, None) => {
                    ui.label(RichText::new("이어하기 정보를 불러오는 중…").font(font(ty::BODY)).color(c::text_3()));
                }
            }
            let name = resume.data.as_ref().map(|r| r.project_name.clone()).unwrap_or_default();
            days(app, ui, &name, range.data.as_deref(), range.error.map(|e| e.message), span, tab);
        });
    });
}

/// A button that may be the area's one ember action, or disabled with a reason.
fn action(ui: &mut egui::Ui, text: &str, enabled: bool, primary: bool, why_not: &str) -> bool {
    let (fill, fg) = if primary && enabled { (c::ember(), c::on_ember()) } else { (c::control(), c::text()) };
    let b =
        egui::Button::new(RichText::new(text).font(medium(12.5)).color(fg)).fill(fill).min_size(Vec2::new(0.0, 32.0));
    ui.add_enabled(enabled, b).on_disabled_hover_text(why_not).clicked()
}

fn resume_card(app: &mut App, ui: &mut egui::Ui, r: &Resume) {
    let mut act: Option<u8> = None;
    egui::Frame::new().fill(c::panel_2()).corner_radius(CornerRadius::same(14)).inner_margin(Margin::same(18)).show(
        ui,
        |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 14.0;
            crate::views::layout::title_and_actions(
                ui,
                240.0,
                380.0,
                |ui| {
                    ui.spacing_mut().item_spacing.y = 3.0;
                    match &r.last {
                        Some(l) => {
                            let local = fmt::local(l.last_at);
                            let sub = format!(
                                "{} 마지막 작업 · {} · {}",
                                fmt::day_label(local.date_naive()),
                                local.format("%H:%M"),
                                l.session.tool.label()
                            );
                            ui.label(RichText::new(sub).font(font(12.0)).color(c::text_3()));
                            theme::truncated(ui, l.session.title.clone(), semibold(20.0), c::text_strong());
                        }
                        None => {
                            ui.label(RichText::new("이어하기").font(font(12.0)).color(c::text_3()));
                            ui.label(
                                RichText::new("아직 이 프로젝트에서 시작한 세션이 없어요")
                                    .font(semibold(17.0))
                                    .color(c::text_strong()),
                            );
                        }
                    }
                },
                |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let running = r.last.as_ref().is_some_and(|l| l.running);
                    let resumable = r.last.as_ref().is_some_and(|l| {
                        !l.running
                            && l.surviving_run.is_none()
                            && l.session.tool.is_agent()
                            && l.session.provider_conv_id.is_some()
                            && l.workspace_exists
                    });
                    let handover_primary = !running && !resumable;
                    // Right to left: the last added is leftmost.
                    if action(ui, "새 대화에 인계", true, handover_primary, "") {
                        act = Some(2);
                    }
                    let why_resume = if running {
                        "실행 중이에요. '살아 있는 실행 열기'를 쓰세요"
                    } else if r.last.as_ref().is_some_and(|l| l.surviving_run.is_some()) {
                        "이전 프로세스가 끝나면 재개할 수 있어요"
                    } else if r.last.as_ref().is_some_and(|l| !l.workspace_exists) {
                        "작업 폴더를 찾을 수 없어 재개할 수 없어요"
                    } else {
                        "재개할 수 있는 대화 ID가 없어요"
                    };
                    if action(ui, "같은 대화 재개", resumable, resumable, why_resume) {
                        act = Some(1);
                    }
                    if action(ui, "살아 있는 실행 열기", running, running, "지금 실행 중이 아니에요")
                    {
                        act = Some(0);
                    }
                },
            );
            if !r.root_exists {
                ui.horizontal_wrapped(|ui| {
                    theme::chip(
                        ui,
                        theme::Tone::Check,
                        "프로젝트 폴더를 찾을 수 없어요 · 기록은 그대로 읽을 수 있어요",
                    );
                });
            }
            let w = ui.available_width();
            let cols = if w >= 2.0 * 240.0 + 16.0 { 2 } else { 1 };
            let col_w = if cols == 2 { (w - 16.0) / 2.0 } else { w };
            let draw = |app: &mut App, ui: &mut egui::Ui, i: usize| match i {
                0 => crate::views::notes::timeline_list(app, ui, r.project_id),
                _ => items(app, ui, r),
            };
            if cols == 2 {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 16.0;
                    for i in 0..2 {
                        ui.allocate_ui(Vec2::new(col_w, 0.0), |ui| {
                            ui.set_width(col_w);
                            ui.vertical(|ui| draw(app, ui, i));
                        });
                    }
                });
            } else {
                for i in 0..2 {
                    ui.vertical(|ui| draw(app, ui, i));
                }
            }
        },
    );
    match (act, &r.last) {
        (Some(2), _) => handover::open(app, r),
        (Some(a), Some(l)) => {
            let ws = WsKey { host: HostKey::Local, id: l.session.workspace_id };
            if a == 1 {
                actions::restart_session(app, HostKey::Local, l.session.id, true);
            }
            actions::open_session(app, r.project_id, ws, l.session.id, l.session.hidden);
            crate::terminal::focus(app, HostKey::Local, l.session.id);
        }
        _ => {}
    }
}

fn save(app: &mut App, project: ProjectId, memo: String, items: Vec<NoteItem>) {
    app.hub.call::<TimelineSaveNote>(HostKey::Local, SaveNote { project_id: project, memo, items }, |app, res| {
        if let Err(e) = res {
            app.toast_error(&format!("남은 일을 저장하지 못했어요: {}", e.message));
        }
    });
}

fn items(app: &mut App, ui: &mut egui::Ui, r: &Resume) {
    ui.spacing_mut().item_spacing.y = 4.0;
    fmt::label(ui, "남은 일");
    let mut changed: Option<Vec<NoteItem>> = None;
    if r.note.items.is_empty() {
        ui.label(RichText::new("적어 둔 일이 없어요").font(font(12.5)).color(c::text_3()));
    }
    for (i, it) in r.note.items.iter().enumerate() {
        ui.horizontal(|ui| {
            let mut done = it.done;
            if ui.checkbox(&mut done, "").on_hover_text(if done { "다시 남은 일로" } else { "끝냄으로 표시" }).changed()
            {
                let mut v = r.note.items.clone();
                v[i].done = done;
                changed = Some(v);
            }
            let color = if it.done { c::text_3() } else { c::text() };
            let mut text = RichText::new(&it.text).font(font(12.5)).color(color);
            if it.done {
                text = text.strikethrough();
            }
            ui.add(egui::Label::new(text).wrap());
            if crate::shell::widgets::icon_btn(ui, crate::icons::X, "남은 일에서 지우기", 20.0, 20.0, 11.0).clicked()
            {
                let mut v = r.note.items.clone();
                v.remove(i);
                changed = Some(v);
            }
        });
    }
    ui.horizontal(|ui| {
        let field = ui.add(
            egui::TextEdit::singleline(&mut app.feat.timeline.note.new_item)
                .font(font(12.5))
                .hint_text("남은 일 추가")
                .desired_width(ui.available_width() - 48.0),
        );
        let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let add =
            ui.add_enabled(!app.feat.timeline.note.new_item.trim().is_empty(), egui::Button::new("추가")).clicked();
        if (enter || add) && !app.feat.timeline.note.new_item.trim().is_empty() {
            let mut v = r.note.items.clone();
            v.push(NoteItem {
                text: std::mem::take(&mut app.feat.timeline.note.new_item).trim().to_string(),
                done: false,
            });
            changed = Some(v);
        }
    });
    if let Some(v) = changed {
        save(app, r.project_id, r.note.memo.clone(), v);
    }
}

fn days(
    app: &mut App,
    ui: &mut egui::Ui,
    name: &str,
    range: Option<&Range>,
    error: Option<String>,
    span: i64,
    tab: TabId,
) {
    ui.spacing_mut().item_spacing.y = 12.0;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(6.0, 8.0);
        ui.label(RichText::new(format!("{name} 타임라인")).font(semibold(14.0)).color(c::text_strong()));
        ui.add_space(8.0);
        let limit = if ui.max_rect().width() < 420.0 { 8 } else { 24 };
        let short: String = name.chars().take(limit).collect();
        if theme::segmented(ui, &[Seg::text("모든 프로젝트"), Seg::text(&short)], 1, 22.0) == Some(0) {
            retarget(app, tab, None);
        }
        let period = fmt::chip_button(ui, &format!("기간: {span}일"), span != 7, true);
        egui::Popup::menu(&period).show(|ui| {
            for s in SPANS {
                if ui.selectable_label(span == s, format!("{s}일")).clicked() {
                    app.feat.timeline.span = s;
                    ui.close();
                }
            }
        });
        kind_chips(app, ui);
    });
    let Some(range) = range else {
        match error {
            Some(e) => {
                theme::chip(ui, theme::Tone::Recover, "타임라인을 읽지 못했어요");
                ui.label(RichText::new(e).font(font(ty::SMALL)).color(c::text_2()));
            }
            None => {
                ui.label(RichText::new("기록을 모으는 중…").font(font(ty::BODY)).color(c::text_3()));
            }
        }
        return;
    };
    if let Some(note) = range.projects.first().and_then(|p| p.commits_note.clone()) {
        ui.horizontal_wrapped(|ui| {
            theme::chip(ui, theme::Tone::Check, &note);
        });
    }
    let mut days: Vec<_> = range.days.iter().collect();
    days.sort_by_key(|d| std::cmp::Reverse(d.day));
    if days.is_empty() {
        ui.label(
            RichText::new(format!("최근 {span}일에는 남은 기록이 없어요.")).font(font(ty::BODY)).color(c::text_3()),
        );
        return;
    }
    let off = app.feat.timeline.kinds_off.clone();
    for d in days {
        let narrow = ui.available_width() < 480.0;
        let layout = if narrow {
            egui::Layout::top_down(egui::Align::Min)
        } else {
            egui::Layout::left_to_right(egui::Align::Min)
        };
        ui.with_layout(layout, |ui| {
            ui.spacing_mut().item_spacing.x = 16.0;
            ui.allocate_ui(Vec2::new(72.0, 0.0), |ui| {
                ui.set_width(72.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    ui.label(RichText::new(fmt::day_label(d.day)).font(medium(13.0)).color(c::text_strong()));
                    let sub = format!(
                        "{}월 {}일 {}",
                        chrono::Datelike::month(&d.day),
                        chrono::Datelike::day(&d.day),
                        fmt::weekday(d.day)
                    );
                    ui.label(RichText::new(sub).font(font(11.5)).color(c::text_3()));
                    ui.label(RichText::new(format!("기록 {}건", d.count)).font(font(11.5)).color(c::text_3()));
                });
            });
            let rest = ui.available_width();
            ui.vertical(|ui| {
                ui.set_width(rest);
                let (top, _) = ui.allocate_exact_size(Vec2::new(rest, 0.0), egui::Sense::hover());
                ui.spacing_mut().item_spacing.y = 2.0;
                let shown: Vec<_> = d.events.iter().filter(|e| !off.contains(&e.kind)).collect();
                for e in &shown {
                    event_row(app, ui, e, d.project_id, true);
                }
                if shown.is_empty() {
                    ui.label(RichText::new("선택한 종류의 기록이 없어요.").font(font(12.0)).color(c::text_3()));
                }
                let bottom = ui.min_rect().bottom();
                ui.painter().vline(top.left() - 8.0, top.top()..=bottom, egui::Stroke::new(1.0, c::control_hover()));
            });
        });
    }
}
