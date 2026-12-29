//! The window and this computer's host run different builds.
//!
//! The host keeps running when the window closes, so replacing the app leaves the previous host
//! running under the new window: the version number can stay the same while the code differs.
//! Both report their build ([`runwick_core::build_id`]); on a mismatch the title bar shows a pill
//! (`shell/titlebar.rs`) that opens this dialog.
//! - The host is older (it started before this window opened): restart it. Running CLIs are
//!   listed and stopped first, as with 작업까지 종료; the window then reconnects to a host started
//!   from its own program and goes on with the stopped conversations as they are shown.
//! - The window is older (the host started after this window, from the replaced program): close
//!   the window and open Runwick again. Runs keep going.

use crate::App;
use crate::client::{ConnState, HostKey};
use crate::shell::{data, dialog, dialog_title};
use crate::state::ToastKind;
use crate::theme::{self, Tone, c, font, medium, mono};
use egui::{CornerRadius, Margin, RichText};
use runwick_core::Ts;
use runwick_core::api::host::{HostInfo, HostShutdown, ShutdownParams};
use runwick_core::api::sessions::SessionId;
use runwick_core::build_id;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// How long to wait for the new host once the old one was asked to stop.
const RESTART_WAIT: Duration = Duration::from_secs(40);

#[derive(Default)]
pub struct State {
    restarting: Option<Restarting>,
}

struct Restarting {
    since: Instant,
    /// The old host answered; it exits right after.
    confirmed: bool,
    /// Sessions the old host stopped, continued afterwards.
    stopped: Vec<SessionId>,
    failed: Option<String>,
}

impl State {
    pub fn restarting(&self) -> bool {
        self.restarting.is_some()
    }
}

/// Which side runs the previous build.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stale {
    Host,
    Window,
}

static WINDOW_STARTED: OnceLock<Ts> = OnceLock::new();

/// Remember when this window started; called once at launch.
pub fn mark_started() {
    WINDOW_STARTED.get_or_init(runwick_core::now);
}

/// `ours`: this window's build; `host`: the host's (empty from hosts that predate the field).
pub fn compare(ours: Option<&str>, host: &str, host_started: Ts, window_started: Ts) -> Option<Stale> {
    let ours = ours?;
    if host == ours {
        return None;
    }
    // A host without a build id is older than this check, hence than this window. Otherwise the
    // program that started first is the one from before the update.
    if host.is_empty() || host_started <= window_started { Some(Stale::Host) } else { Some(Stale::Window) }
}

/// Whether this computer's host and this window run different builds.
pub fn stale(app: &App) -> Option<Stale> {
    let ConnState::Connected(info) = app.hub.state(HostKey::Local) else {
        return None;
    };
    compare(build_id::get(), &info.build, info.started_at, *WINDOW_STARTED.get_or_init(runwick_core::now))
}

/// Title bar pill: words and tooltip.
pub fn pill_text(which: Stale) -> (&'static str, &'static str) {
    match which {
        Stale::Host => (
            "업데이트 적용",
            "앱은 새 버전인데 실행 관리자는 이전 버전으로 계속 돌고 있어요. 눌러서 새 버전으로 다시 시작하세요.",
        ),
        Stale::Window => (
            "창 다시 열기",
            "실행 관리자는 새 버전인데 이 창은 업데이트 전에 열렸어요. 창을 닫고 Runwick을 다시 열면 새 버전으로 열려요.",
        ),
    }
}

pub fn show_modal(app: &mut App, ctx: &egui::Context) -> bool {
    if app.feat.update.restarting.is_some() {
        return show_restarting(app, ctx);
    }
    let (Some(which), Some(info)) = (stale(app), app.hub.local_info()) else {
        // Nothing to do any more (or not connected): the pill is gone too.
        return false;
    };
    match which {
        Stale::Host => ask_restart(app, ctx, &info),
        Stale::Window => ask_reopen(app, ctx, &info),
    }
}

/// Both builds, so the difference is visible rather than claimed.
fn builds(ui: &mut egui::Ui, info: &HostInfo) {
    let ours = build_id::get().map(build_id::short).unwrap_or("확인할 수 없음");
    let host = if info.build.is_empty() { "기록 없음 (이전 버전)" } else { build_id::short(&info.build) };
    let started = info.started_at.with_timezone(&chrono::Local).format("%-m월 %-d일 %H:%M");
    egui::Frame::new()
        .fill(c::control())
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 2.0;
            let line = |ui: &mut egui::Ui, who: &str, what: String| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(who).font(medium(12.0)).color(c::text_2()));
                    ui.label(RichText::new(what).font(mono(12.0)).color(c::text()));
                });
            };
            line(ui, "이 창", format!("Runwick {} · 빌드 {ours}", runwick_core::VERSION));
            line(ui, "실행 관리자", format!("Runwick {} · 빌드 {host} · {started} 시작", info.version));
        });
}

fn ask_restart(app: &mut App, ctx: &egui::Context, info: &HostInfo) -> bool {
    let running = super::lifecycle::running_sessions(app);
    let known = running.is_some();
    let running = running.unwrap_or_default();
    let statuses = super::lifecycle::capture_statuses(app);
    let rows: Vec<(String, String, &'static str)> = running
        .iter()
        .map(|s| {
            let meta = format!("{} · {}", s.session.tool.label(), super::lifecycle::ws_name(app, HostKey::Local, s));
            (s.session.title.clone(), meta, super::lifecycle::after_stop(s, statuses.as_deref()))
        })
        .collect();
    let mut act = None;
    let ((), close) = dialog(ctx, "update", 560.0, |ui| {
        let title = if running.is_empty() {
            "실행 관리자를 새 버전으로 다시 시작할까요?".to_string()
        } else {
            format!("실행 {}개를 멈추고 새 버전으로 다시 시작할까요?", running.len())
        };
        dialog_title(
            ui,
            &title,
            Some(
                "실행 관리자는 창을 닫아도 CLI를 이어 돌리려고 따로 계속 실행돼요. 그래서 앱을 새로 설치해도 이전 버전 그대로이고, 새 창의 기능과 맞지 않아 오류가 날 수 있어요.",
            ),
        );
        builds(ui, info);
        ui.add_space(4.0);
        if !known {
            ui.label(RichText::new("실행 상태를 아직 확인하지 못했어요.").font(font(12.5)).color(c::text_2()));
        }
        if !rows.is_empty() {
            egui::ScrollArea::vertical().max_height(240.0).show(ui, |ui| {
                egui::Frame::new().fill(c::control()).corner_radius(CornerRadius::same(8)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = 0.0;
                    for (title, meta, after) in &rows {
                        egui::Frame::new().inner_margin(Margin::symmetric(12, 6)).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                theme::status_dot(ui, Tone::Running, false);
                                let w = (ui.available_width() - 110.0).max(80.0);
                                ui.vertical(|ui| {
                                    ui.set_width(w);
                                    ui.spacing_mut().item_spacing.y = 0.0;
                                    theme::truncated(ui, title, medium(13.0), c::text_strong());
                                    theme::truncated(ui, meta, font(12.0), c::text_2());
                                });
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    ui.label(RichText::new(*after).font(font(12.0)).color(c::text_2()));
                                });
                            });
                        });
                    }
                });
            });
            ui.add(
                egui::Label::new(
                    RichText::new(
                        "실제로 멈췄는지 확인한 뒤에 다시 시작해요. 다시 연결되면 멈춘 세션 중 이어갈 것을 고를 수 있고, 대화와 기록은 지워지지 않아요.",
                    )
                    .font(font(12.5))
                    .color(c::text()),
                )
                .wrap(),
            );
        }
        ui.add_space(8.0);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let go = if running.is_empty() {
                ui.add_enabled_ui(known, |ui| theme::primary_button(ui, "다시 시작")).inner
            } else {
                ui.add_enabled_ui(known, |ui| theme::danger_button(ui, "실행 멈추고 다시 시작")).inner
            };
            crate::terminal::verify::target("update:restart", go.rect);
            if go.clicked() {
                act = Some(true);
            }
            if theme::secondary_button(ui, "나중에").clicked() {
                act = Some(false);
            }
        });
    });
    match act {
        Some(true) => {
            restart(app);
            true
        }
        Some(false) => false,
        None => !close,
    }
}

fn restart(app: &mut App) {
    app.feat.update.restarting =
        Some(Restarting { since: Instant::now(), confirmed: false, stopped: Vec::new(), failed: None });
    app.hub.call::<HostShutdown>(HostKey::Local, ShutdownParams { stop_runs: true }, |app, res| {
        let mut warn = None;
        let outcome = match res {
            Ok(report) => {
                if !report.leftovers.is_empty() {
                    let list = data::all_sessions(app, HostKey::Local).data;
                    let named = super::lifecycle::leftover_rows(
                        &report.leftovers,
                        list.as_deref().map(|v| v.as_slice()).unwrap_or(&[]),
                    );
                    let names: Vec<String> = named.into_iter().map(|(title, _)| title).collect();
                    warn = Some(format!(
                        "실행 {}개를 다 멈추지 못했어요 ({}). 남은 프로세스는 활동 모니터에서 종료해 주세요.",
                        names.len(),
                        names.join(", ")
                    ));
                }
                Ok(report.stopped)
            }
            Err(e) => Err(e.message),
        };
        if let Some(r) = app.feat.update.restarting.as_mut() {
            match outcome {
                Ok(stopped) => {
                    r.confirmed = true;
                    r.since = Instant::now();
                    r.stopped = stopped;
                }
                Err(e) => r.failed = Some(format!("실행 관리자를 멈추지 못했어요: {e}")),
            }
        }
        if let Some(w) = warn {
            app.toast_error(&w);
        }
    });
}

fn show_restarting(app: &mut App, ctx: &egui::Context) -> bool {
    // Done once this computer's host answers with the window's own build. A lost answer from the
    // old host (it exits right after replying) does not matter then.
    if app.hub.state(HostKey::Local).is_connected() && stale(app).is_none() {
        let stopped = app.feat.update.restarting.take().map(|r| r.stopped).unwrap_or_default();
        app.toast(ToastKind::Success, "실행 관리자를 새 버전으로 다시 시작했어요");
        if !stopped.is_empty() {
            super::lifecycle::after_restart(app, stopped);
        }
        return false;
    }
    let Some(r) = app.feat.update.restarting.as_ref() else {
        return false;
    };
    let confirmed = r.confirmed;
    let failed = r.failed.clone().or_else(|| {
        (r.since.elapsed() > RESTART_WAIT)
            .then(|| "새 실행 관리자에 연결하지 못했어요. Runwick을 닫았다가 다시 열어 주세요.".to_string())
    });
    if failed.is_none() {
        ctx.request_repaint_after(Duration::from_millis(250));
    }
    let mut done = false;
    let ((), close) = dialog(ctx, "update-restarting", 480.0, |ui| match &failed {
        Some(why) => {
            dialog_title(ui, "다시 시작하지 못했어요", Some(why));
            ui.add_space(8.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if theme::secondary_button(ui, "닫기").clicked() {
                    done = true;
                }
            });
        }
        None => {
            let desc = if confirmed {
                "새 버전 실행 관리자를 시작하고 연결하고 있어요."
            } else {
                "실행 중인 CLI를 멈추고 있어요. 실제로 멈췄는지 확인한 뒤에 다시 시작해요."
            };
            dialog_title(ui, "실행 관리자를 다시 시작하는 중…", Some(desc));
            ui.add(egui::Spinner::new().size(16.0).color(c::text_2()));
        }
    });
    if failed.is_some() && (done || close) {
        app.feat.update.restarting = None;
        return false;
    }
    true
}

fn ask_reopen(app: &mut App, ctx: &egui::Context, info: &HostInfo) -> bool {
    let mut act = None;
    let ((), close) = dialog(ctx, "update", 520.0, |ui| {
        dialog_title(
            ui,
            "이 창은 이전 버전이에요",
            Some(
                "실행 관리자는 새 버전으로 다시 시작됐는데, 이 창은 업데이트 전에 열린 창이에요. 창을 닫고 Runwick을 다시 열면 새 버전으로 열려요. 실행 중인 CLI는 창을 닫아도 계속돼요.",
            ),
        );
        builds(ui, info);
        ui.add_space(8.0);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if theme::primary_button(ui, "창 닫기").clicked() {
                act = Some(true);
            }
            if theme::secondary_button(ui, "나중에").clicked() {
                act = Some(false);
            }
        });
    });
    match act {
        Some(true) => {
            super::notes::flush(app, super::notes::model::Flush::WindowClose);
            super::docs::save_drafts(app);
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            false
        }
        Some(false) => false,
        None => !close,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Modal;
    use chrono::TimeZone;

    #[test]
    fn the_program_that_started_first_is_the_stale_one() {
        let at = |h| chrono::Utc.with_ymd_and_hms(2026, 12, 10, h, 0, 0).unwrap();
        let (window, before, after) = (at(10), at(9), at(11));
        // Same build, or this window cannot tell: nothing to say.
        assert_eq!(compare(Some("a"), "a", before, window), None);
        assert_eq!(compare(None, "b", before, window), None);
        // The app was replaced while the host kept running.
        assert_eq!(compare(Some("a"), "b", before, window), Some(Stale::Host));
        // The host predates the build field: older than this window whenever it started.
        assert_eq!(compare(Some("a"), "", after, window), Some(Stale::Host));
        // The host was restarted from the replaced program under a window opened before.
        assert_eq!(compare(Some("a"), "b", after, window), Some(Stale::Window));
    }

    #[test]
    fn the_dialog_closes_itself_when_the_builds_match() {
        let ctx = egui::Context::default();
        let mut app = App::offline(&ctx);
        let mut keep = true;
        let mut output = ctx.run_ui(egui::RawInput::default(), |_| keep = show_modal(&mut app, &ctx));
        output.textures_delta.clear();
        assert!(!keep);
        assert_eq!(app.ui.modal, None::<Modal>);
    }
}
