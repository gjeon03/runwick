//! Artifact destinations belong to the host and workspace that produced the message.
#[cfg(target_os = "macos")]
mod web;

use crate::{App, client::HostKey, state::WsKey, views::docs};
use pulldown_cmark::{Event, Parser, Tag, TagEnd};
use std::collections::HashSet;
use std::path::{Component, Path};
use std::sync::Arc;
use url::{Host, Url};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Target {
    File(String),
    Web(Url),
}

pub(crate) fn http_url(raw: &str) -> Option<Url> {
    if raw.contains(['\\', '\n', '\r', '\t'])
        || !raw
            .split_once("://")
            .is_some_and(|(s, _)| s.eq_ignore_ascii_case("http") || s.eq_ignore_ascii_case("https"))
    {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    (matches!(url.scheme(), "https" | "http")
        && url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none())
    .then_some(url)
}

fn filename_hint(raw: &str) -> bool {
    let name = Path::new(raw).file_name().and_then(|v| v.to_str()).unwrap_or_default();
    docs::model::Kind::of(name) != docs::model::Kind::Text
        || matches!(name.to_ascii_lowercase().as_str(), "readme" | "license" | "changelog")
        || name.rsplit_once('.').is_some_and(|(stem, ext)| {
            // `.txt` alone is a kind of file, not one.
            !stem.is_empty()
                && matches!(
                    ext.to_ascii_lowercase().as_str(),
                    "txt" | "log" | "csv" | "tsv" | "rtf" | "svg" | "png" | "jpeg" | "jpg" | "gif" | "pdf"
                )
        })
}

fn file(raw: &str, root: Option<&str>, explicit: bool) -> Option<String> {
    // File links may include the line/fragment a CLI prints for an editor. The document tab
    // itself is keyed by the file's workspace-relative path.
    let raw = raw.split('#').next()?;
    let mut raw = raw;
    while let Some((name, line)) = raw.rsplit_once(':') {
        if line.is_empty() || !line.bytes().all(|b| b.is_ascii_digit()) {
            break;
        }
        raw = name;
    }
    let path = if raw.starts_with("file://") {
        Url::parse(raw).ok()?.to_file_path().ok()?
    } else {
        let raw = percent_encoding::percent_decode_str(raw).decode_utf8().ok()?;
        if raw.starts_with(['~', '#', '-'])
            || raw.starts_with("//")
            || raw.ends_with('/')
            || raw.contains([':', '\\', '?'])
            || raw.chars().any(char::is_control)
        {
            return None;
        }
        Path::new(raw.as_ref()).to_owned()
    };
    let rel = if path.is_absolute() { path.strip_prefix(Path::new(root?)).ok()? } else { &path };
    let mut parts = Vec::new();
    for component in rel.components() {
        match component {
            Component::Normal(p) => parts.push(p.to_str()?),
            Component::CurDir => {}
            _ => return None,
        }
    }
    let path = parts.join("/");
    (!path.is_empty()
        && (explicit
            || filename_hint(&path)
            || raw.starts_with("./")
            || (path.contains('/') && Path::new(&path).extension().is_some())))
    .then_some(path)
}

fn targets(text: &str, root: Option<&str>) -> Vec<Target> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut add = |raw: &str, explicit: bool| {
        let target = http_url(raw).map(Target::Web).or_else(|| file(raw, root, explicit).map(Target::File));
        if let Some(t) = target
            && seen.insert(t.clone())
        {
            out.push(t);
        }
    };
    let mut link_depth = 0;
    let mut code_block = false;
    for event in Parser::new(text) {
        match event {
            Event::Start(Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. }) => {
                if link_depth == 0 {
                    add(&dest_url, true);
                }
                link_depth += 1;
            }
            Event::End(TagEnd::Link | TagEnd::Image) => link_depth -= 1,
            Event::Start(Tag::CodeBlock(_)) => code_block = true,
            Event::End(TagEnd::CodeBlock) => code_block = false,
            Event::Code(s) if link_depth == 0 && !s.chars().any(char::is_whitespace) => add(&s, false),
            Event::Text(s) if link_depth == 0 => {
                for token in s.split_whitespace() {
                    let token = token
                        .trim_start_matches(['(', '[', '<', '"', '\''])
                        .trim_end_matches([',', '.', ';', '!', ']', '>', '"', '\'']);
                    let token = if token.ends_with(')') && token.matches(')').count() > token.matches('(').count() {
                        token.trim_end_matches(')')
                    } else {
                        token
                    };
                    if !code_block || token.starts_with("http") {
                        add(token, false);
                    }
                }
            }
            _ => {}
        }
    }
    out
}

#[derive(Default)]
struct Destinations;

impl egui::cache::ComputerMut<(&str, Option<&str>), Arc<Vec<Target>>> for Destinations {
    fn compute(&mut self, (text, root): (&str, Option<&str>)) -> Arc<Vec<Target>> {
        Arc::new(targets(text, root))
    }
}

#[cfg(any(target_os = "macos", test))]
fn loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(ip)) => ip == std::net::Ipv4Addr::LOCALHOST,
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

pub(crate) fn device_address(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(d)) => {
            let d = d.trim_end_matches('.');
            !d.contains('.') || d.ends_with(".localhost") || d.ends_with(".local")
        }
        Some(Host::Ipv4(ip)) => ip.is_loopback() || ip.is_private() || ip.is_link_local() || ip.is_unspecified(),
        Some(Host::Ipv6(ip)) => {
            ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_unique_local()
                || ip.is_unicast_link_local()
                || ip
                    .to_ipv4_mapped()
                    .is_some_and(|p| p.is_loopback() || p.is_private() || p.is_link_local() || p.is_unspecified())
        }
        None => false,
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
enum WebAction {
    #[cfg(target_os = "macos")]
    Preview,
    Copy,
    Browser,
}

fn web_action(url: &Url, host: HostKey, foreign_origin: bool) -> WebAction {
    let remote = foreign_origin || host != HostKey::Local;
    if remote && device_address(url) {
        return WebAction::Copy;
    }
    #[cfg(target_os = "macos")]
    if !remote && loopback(url) {
        return WebAction::Preview;
    }
    WebAction::Browser
}

fn file_chip(ui: &mut egui::Ui, path: &str) -> egui::Response {
    use crate::{icons, theme};
    let name = path.rsplit('/').next().unwrap_or(path);
    let mut job = egui::text::LayoutJob::default();
    let format =
        |font, color| egui::TextFormat { font_id: font, color, valign: egui::Align::Center, ..Default::default() };
    job.append(icons::FILE_TEXT, 0.0, format(theme::icon_font(12.0), theme::c::text_3()));
    job.append(name, 6.0, format(theme::font(12.5), theme::c::text_2()));
    let button = egui::Button::new(job).fill(theme::c::row()).corner_radius(6).min_size(egui::vec2(0.0, 24.0));
    let response = ui.add(button);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("파일 열기 · {path}")));
    response.on_hover_text(format!("파일 열기 · {path}"))
}

/// The message is drawn by the caller. All file reads and URL loads begin with a click.
pub(crate) fn show(
    app: &mut App,
    ui: &mut egui::Ui,
    ws: WsKey,
    text: &str,
    root: Option<&str>,
    foreign_origin: bool,
    _input_id: egui::Id,
) {
    let links = ui.ctx().memory_mut(|m| {
        m.caches.cache::<egui::cache::FrameCache<Arc<Vec<Target>>, Destinations>>().get((text, root)).clone()
    });
    if links.is_empty() {
        return;
    }
    ui.horizontal_wrapped(|ui| {
        for target in links.iter() {
            match target {
                Target::File(path) => {
                    if file_chip(ui, path).clicked() {
                        docs::open_preview(app, ws, path, foreign_origin);
                    }
                }
                Target::Web(url) => match web_action(url, ws.host, foreign_origin) {
                    WebAction::Copy => {
                        if ui
                            .link(format!("원격 주소 복사 · {url}"))
                            .on_hover_text("해당 기기의 브라우저에서 열 수 있어요")
                            .clicked()
                        {
                            ui.ctx().copy_text(url.to_string());
                            app.toast_info("원격 주소를 복사했어요");
                        }
                    }
                    #[cfg(target_os = "macos")]
                    WebAction::Preview => {
                        if ui.link(format!("웹 미리보기 · {url}")).clicked()
                            && let Err(e) = web::open(url, ui.ctx(), _input_id)
                        {
                            app.toast_error(e);
                        }
                        ui.hyperlink_to("브라우저에서 열기", url).on_hover_text("기본 브라우저에서 이 로컬 주소 열기");
                    }
                    WebAction::Browser => {
                        ui.hyperlink_to(format!("브라우저에서 열기 · {url}"), url);
                    }
                },
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kind_of_file_is_no_file() {
        assert_eq!(targets("`.txt` 파일과 `a.txt`", None), vec![Target::File("a.txt".into())]);
    }

    #[test]
    fn references_keep_the_workspace_and_do_not_turn_other_schemes_into_files() {
        let text = "[결과](<docs/final report.md#summary>) `src/lib.rs:24:2` \
          [again](src/lib.rs) [abs](/ws/here/a%20b.html) [other](/ws/here2/z.md) \
          [outside](../secret.txt) [encoded](%2e%2e/x.txt) [bad](javascript:alert) \
          [remote file](file://other/test) [ok](file:///ws/here/test.md)";
        assert_eq!(
            targets(text, Some("/ws/here")),
            vec![
                Target::File("docs/final report.md".into()),
                Target::File("src/lib.rs".into()),
                Target::File("a b.html".into()),
                Target::File("test.md".into()),
            ]
        );
        assert!(targets("[x](/ws/elsewhere/secret.md)", None).is_empty());
        assert!(targets("use version 0.2 or example.com", None).is_empty());
    }

    #[test]
    fn browser_urls_are_canonical_and_remote_services_stay_on_their_device() {
        for raw in ["http://localhost:3000/", "http://127.1/", "http://2130706433", "http://[::1]/"] {
            let u = http_url(raw).unwrap();
            assert!(loopback(&u) && device_address(&u));
        }
        for raw in
            ["http://x.localhost./", "http://printer.local/", "http://192.168.2.11", "http://[::ffff:127.0.0.1]/"]
        {
            assert!(device_address(&http_url(raw).unwrap()));
        }
        let localhost = http_url("http://127.0.0.1:8080").unwrap();
        assert_eq!(web_action(&localhost, HostKey::Local, true), WebAction::Copy);
        assert_eq!(web_action(&localhost, HostKey::Device(uuid::Uuid::nil()), false), WebAction::Copy);
        #[cfg(target_os = "macos")]
        assert_eq!(web_action(&localhost, HostKey::Local, false), WebAction::Preview);
        let web = http_url("https://example.org/demo#/view").unwrap();
        assert!(!device_address(&web) && !loopback(&web));
        assert_eq!(
            targets("[site](https://example.org/demo#/view) https://example.org/demo#/view", None),
            vec![Target::Web(web)]
        );
        for bad in ["https://user:pass@localhost", "javascript://example.org", "file:///tmp/doc", "http:broken://x"] {
            assert!(http_url(bad).is_none());
        }
    }
}
