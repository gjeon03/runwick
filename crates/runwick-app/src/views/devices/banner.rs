//! Above a device's terminal (RemoteLost, RemoteSpace): connection lost with the last confirmed
//! time and its cause, reconnected, disconnected on purpose, refused (version), and input typed
//! while unreachable. The terminal below keeps its last screen.

use crate::App;
use crate::client::HostKey;
use crate::icons;
use crate::remote::{self, Status, unsent};
use crate::state::SettingsSection;
use crate::theme::{self, c, font, icon, medium, semibold, ty};
use egui::{CornerRadius, RichText};
use runwick_core::api::devices::DeviceId;
use runwick_core::api::projects::ById;
use runwick_core::api::sessions::{SessionId, SessionsGet};
use runwick_core::josa;

/// Keep what is typed into a device's terminal while it is unreachable (never sent by itself).
pub fn capture_unsent(app: &mut App, ctx: &egui::Context, host: HostKey, session: SessionId, composing: bool) {
    let HostKey::Device(id) = host else { return };
    if remote::status(app, id).is_connected() {
        if let Some(live) = crate::terminal::attached_live(app, host, session) {
            let run = live.run;
            app.feat.devices.remote.unsent.observe((host, session), run);
        }
        return;
    }
    if app.ui.covered() || app.shell.modal.confirmation_open() {
        return;
    }
    if crate::terminal::focused_session(app) != Some((host, session)) {
        return;
    }
    let keys = unsent::typed(ctx.input(|i| i.events.clone()), composing);
    app.feat.devices.remote.unsent.capture((host, session), &keys);
}

/// Icon, its color, title, message, cause line and the action (label, primary, act).
type Head = (&'static str, egui::Color32, String, String, Option<String>, Option<(&'static str, bool, Act)>);

enum Act {
    Reconnect,
    DismissBack,
    Settings,
    Send,
    Copy,
    Drop,
    DismissUnsent,
    DismissStop,
}

/// Draw the banner when one applies. Returns whether the device is live (connected and used).
pub fn show(app: &mut App, ui: &mut egui::Ui, host: HostKey, session: SessionId) -> bool {
    let HostKey::Device(id) = host else {
        return true;
    };
    let name = remote::device_name(app, id);
    let status = remote::status(app, id);
    let live = status.is_connected();
    let key = (host, session);
    let mut acts = Vec::new();
    let record = app.hub.query::<SessionsGet>(host, &ById { id: session }).data;
    let tool = record.as_ref().map(|r| r.session.tool.label()).unwrap_or("CLI");

    let head: Option<Head> = match &status {
        Status::Connected(_) => {
            if let Some((title, msg)) = super::space::stop_note(app, id) {
                Some((icons::CIRCLE_STOP, c::grey(), title, msg, None, Some(("닫기", false, Act::DismissStop))))
            } else if let Some(b) = remote::back(app, id) {
                let alive = crate::terminal::live(app, host, session)
                    .or_else(|| record.as_ref().and_then(|r| r.live.clone()))
                    .is_some_and(|l| l.pid.is_some());
                let gap = if b.after.as_secs() < 60 {
                    "잠깐 끊긴".to_string()
                } else {
                    format!("끊긴 {}", remote::duration_words(b.after))
                };
                let msg = if alive {
                    format!("{gap} 동안에도 {name}에서 실행은 계속됐어요. 지금 화면을 다시 받아 왔어요.")
                } else {
                    format!("{gap} 사이 이 실행은 끝났어요. 기록은 {name}에 남아 있어요.")
                };
                // The held input must be decided before the note goes away.
                let pending = app.feat.devices.remote.unsent.get(&key).is_some_and(|h| !h.state.finished());
                let act = (!pending).then_some(("닫기", false, Act::DismissBack));
                Some((icons::CHECK, c::mint(), "다시 연결됐어요".into(), msg, None, act))
            } else {
                None
            }
        }
        Status::Off => Some((
            icons::UNPLUG,
            c::grey(),
            "연결을 끊었어요".into(),
            format!("{name}의 실행은 계속돼요. 다시 연결하면 지금 상태부터 보여 드릴게요."),
            None,
            Some(("다시 연결", true, Act::Reconnect)),
        )),
        Status::Unreachable { lost, .. } | Status::Connecting { lost, failure: Some(_), .. } => {
            let cause = remote::explain(&status, &name)
                .map(|(c, e)| format!("원인 · {c} — {e} AI 작업이 실패한 것은 아니에요."));
            let (title, msg) = match lost {
                Some(l) => {
                    let mut m = format!("마지막 확인 {}", remote::clock(l.at_ts));
                    if let Some(n) = l.running.filter(|n| *n > 0) {
                        m.push_str(&format!(" · 그때 실행 {n}개가 돌고 있었어요"));
                    }
                    m.push_str(". 지금 상태는 확인할 수 없어요.");
                    (format!("{} 연결이 끊겼어요", josa::gwa_wa(&name)), m)
                }
                None => {
                    let seen = remote::last_seen(app, id)
                        .map(|t| format!("마지막 확인 {}. ", crate::shell::data::ago(t)))
                        .unwrap_or_default();
                    (format!("{name}에 연결하지 못했어요"), format!("{seen}다시 연결되면 지금 상태를 보여 드릴게요."))
                }
            };
            let connecting = matches!(status, Status::Connecting { .. });
            let act = if connecting {
                ("다시 연결하는 중…", false, Act::Reconnect)
            } else {
                ("다시 연결", true, Act::Reconnect)
            };
            Some((icons::WIFI_OFF, c::grey(), title, msg, cause, Some(act)))
        }
        Status::Connecting { .. } => Some((
            icons::LOADER_CIRCLE,
            c::grey(),
            format!("{name}에 연결하는 중…"),
            "실행은 그 기기에서 계속되고 있어요. 연결되면 지금 화면을 받아 와요.".into(),
            None,
            None,
        )),
        Status::Refused(remote::Refusal::Version { .. }) => Some((
            icons::TRIANGLE_ALERT,
            c::yellow(),
            "Runwick 버전이 달라 연결하지 않았어요".into(),
            remote::explain(&status, &name).map(|x| x.1).unwrap_or_default(),
            None,
            Some(("기기 설정 열기", false, Act::Settings)),
        )),
        Status::Refused(_) | Status::Setup(_) => Some((
            icons::TRIANGLE_ALERT,
            c::yellow(),
            format!("{name}에 연결하지 않았어요"),
            remote::explain(&status, &name).map(|x| x.1).unwrap_or_default(),
            None,
            Some(("기기 설정 열기", false, Act::Settings)),
        )),
        Status::Unknown => None,
    };

    let held = app.feat.devices.remote.unsent.get(&key);
    if head.is_none() && held.is_none() {
        return live;
    }
    egui::Frame::new().fill(c::panel()).inner_margin(egui::Margin { left: 16, right: 14, top: 11, bottom: 12 }).show(
        ui,
        |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 8.0;
            if let Some((glyph, color, title, msg, cause, act)) = head {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    ui.label(icon(glyph, 15.0, color));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                        if let Some((label, primary, a)) = act {
                            let enabled = !label.ends_with('…');
                            let r = ui.add_enabled_ui(enabled, |ui| {
                                if primary {
                                    super::mark(label, theme::primary_button(ui, label))
                                } else {
                                    super::small_button(ui, label)
                                }
                            });
                            if r.inner.clicked() {
                                acts.push(a);
                            }
                        }
                        ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                            ui.spacing_mut().item_spacing.y = 1.0;
                            ui.add(
                                egui::Label::new(RichText::new(title).font(semibold(ty::BODY)).color(c::text_strong()))
                                    .wrap(),
                            );
                            ui.add(egui::Label::new(RichText::new(msg).font(font(12.5)).color(c::text_2())).wrap());
                            if let Some(cause) = cause {
                                ui.add(
                                    egui::Label::new(RichText::new(cause).font(font(12.5)).color(c::text_2())).wrap(),
                                );
                            }
                        });
                    });
                });
            }
            if let Some(h) = held {
                unsent_box(ui, h, live, tool, &mut acts, app, host, session);
            }
        },
    );
    ui.painter().hline(ui.max_rect().x_range(), ui.min_rect().bottom(), egui::Stroke::new(1.0, c::line()));

    for a in acts {
        match a {
            Act::Reconnect => remote::reconnect(app, id),
            Act::DismissBack => remote::dismiss_back(app, id),
            Act::Settings => {
                app.feat.settings.devices.select(id);
                crate::shell::actions::open_settings(app, Some(SettingsSection::Devices));
            }
            Act::Send => send_unsent(app, id, session),
            Act::Copy => {
                if let Some(h) = app.feat.devices.remote.unsent.get(&key) {
                    ui.ctx().copy_text(h.text.clone());
                }
            }
            Act::Drop => app.feat.devices.remote.unsent.discard(&key),
            Act::DismissUnsent => app.feat.devices.remote.unsent.dismiss(&key),
            Act::DismissStop => super::space::dismiss_stop(app, id),
        }
    }
    live
}

#[allow(clippy::too_many_arguments)]
fn unsent_box(
    ui: &mut egui::Ui,
    h: &unsent::Held,
    live: bool,
    tool: &str,
    acts: &mut Vec<Act>,
    app: &App,
    host: HostKey,
    session: SessionId,
) {
    use unsent::State;
    let current = crate::terminal::attached_live(app, host, session);
    let me = app.hub.state(host).info().map(|i| i.client_id);
    let held_elsewhere = current.and_then(|l| l.input_owner_client).is_some_and(|o| Some(o) != me);
    let run = current.and_then(|l| l.run);
    let can_send = live && h.run.is_some() && run == h.run && !held_elsewhere;
    let msg = match &h.state {
        State::ConfirmPaste => {
            "이 터미널에서는 붙여넣은 줄바꿈이 Enter로 입력돼요. 각 줄을 실행할지 확인하세요.".into()
        }
        State::Written => format!("터미널에 입력했어요. {tool}의 응답은 터미널에서 확인하세요."),
        State::Dropped => "초안을 버렸어요.".into(),
        State::Sending { .. } => "전송 중이에요. 터미널에 입력됐는지 확인하고 있어요.".into(),
        State::Uncertain => "전달 여부를 확인해야 해요. 현재 터미널에서 입력이 어디까지 도착했는지 확인하세요.".into(),
        State::Unsupported => "이 실행 관리자는 초안 전송 확인을 지원하지 않아요. 복사한 뒤 직접 입력하세요.".into(),
        State::Editing(Some(reason)) => reason.clone(),
        State::Editing(None) if !live => "연결이 끊긴 동안 쓴 초안이에요. 이 컴퓨터에 보관하고 있어요.".into(),
        State::Editing(None) if crate::terminal::input_update_needed(app, host, session) => {
            "초안은 이 컴퓨터에 보관하고 있어요. 입력하려면 세션을 실행하는 기기의 Runwick을 업데이트하세요.".into()
        }
        State::Editing(None) if current.is_none() => "현재 터미널 화면을 받아 오고 있어요.".into(),
        State::Editing(None) if current.is_some_and(|l| l.pid.is_some() && l.run.is_none()) => {
            "실행 관리자 업데이트가 필요해요. 초안을 복사한 뒤 직접 입력할 수 있어요.".into()
        }
        State::Editing(None) if !can_send && !held_elsewhere => {
            "초안을 작성한 실행을 확인할 수 없어요. 현재 화면을 확인하고 복사한 뒤 직접 입력하세요.".into()
        }
        State::Editing(None) if held_elsewhere => "다른 창이 입력 중이에요. 보내려면 먼저 입력권을 가져오세요.".into(),
        State::Editing(None) => {
            let ga = josa::particle(tool, josa::Particle::IGa);
            let state = match current {
                Some(l) if l.attention.is_some() => "확인을 기다리고 있어요.",
                Some(l) if l.busy => "응답하는 중이에요.",
                _ => "입력을 기다리고 있어요.",
            };
            format!("{tool}{ga} {state} 현재 화면을 확인한 뒤 보내세요.")
        }
    };
    egui::Frame::new()
        .fill(c::row())
        .corner_radius(CornerRadius::same(9))
        .inner_margin(egui::Margin::symmetric(12, 9))
        .outer_margin(egui::Margin { left: 25, ..Default::default() })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    if h.state.finished() {
                        if theme::link_button(ui, "닫기").clicked() {
                            acts.push(Act::DismissUnsent);
                        }
                    } else {
                        if super::small_button(ui, "복사").clicked() {
                            acts.push(Act::Copy);
                        }
                        if !matches!(h.state, State::Sending { .. })
                            && super::mark("버리기", theme::link_button(ui, "버리기")).clicked()
                        {
                            acts.push(Act::Drop);
                        }
                        let send_label = match h.state {
                            State::Editing(_) => Some(format!("{tool}에 보내기")),
                            State::ConfirmPaste => Some("줄마다 실행".into()),
                            _ => None,
                        };
                        if can_send
                            && let Some(label) = send_label
                            && super::small_button(ui, &label).clicked()
                        {
                            acts.push(Act::Send);
                        }
                    }
                    ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            ui.label(
                                RichText::new("연결 중단 중 작성한 초안").font(medium(12.5)).color(c::text_strong()),
                            );
                            if !h.text.is_empty() {
                                ui.label(
                                    RichText::new(format!("“{}”", unsent::preview(&h.text)))
                                        .font(theme::mono(12.5))
                                        .color(c::text_strong()),
                                );
                            }
                        });
                        ui.add(egui::Label::new(RichText::new(msg).font(font(ty::SMALL)).color(c::text_2())).wrap());
                    });
                });
            });
        });
}

/// The person chose to send the held input: only now does it go to the session.
fn send_unsent(app: &mut App, device: DeviceId, session: SessionId) {
    let host = HostKey::Device(device);
    let key = (host, session);
    let Some(live) = crate::terminal::attached_live(app, host, session) else { return };
    let me = app.hub.state(host).info().map(|i| i.client_id);
    if live.input_owner_client.is_some_and(|id| Some(id) != me) {
        return;
    }
    let run = live.run;
    let Some(request) = app.feat.devices.remote.unsent.begin(&key, run) else { return };
    let attempt = request.attempt;
    app.hub.send_draft(device, request, move |app, result| {
        app.feat.devices.remote.unsent.finish(&key, attempt, result);
    });
}
