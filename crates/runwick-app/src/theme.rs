//! Graphite Wick: graphite workshop with one ember. Tokens follow docs/design/README.md §2.
//! Use these helpers instead of ad-hoc colors so every screen stays consistent.

use crate::icons;
use egui::{
    Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Pos2, Response, RichText, Sense,
    Stroke, Ui, Vec2,
};
use runwick_core::api::prefs::Theme;
use runwick_core::api::sessions::Tool;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Color tokens. Each has its dark and its light value; the window shows one set at a time.
pub mod c {
    use egui::Color32;

    const fn rgb(hex: u32) -> Color32 {
        Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
    }

    macro_rules! tokens {
        ($($name:ident: $dark:literal, $light:literal;)*) => {
            $(pub fn $name() -> Color32 {
                if super::light() { const { rgb($light) } } else { const { rgb($dark) } }
            })*
        };
    }

    tokens! {
        claude: 0xEF9A70, 0xB4552F;
        codex: 0x87B7FF, 0x2F66C8;
        // Grounds
        terminal: 0x0B0C0E, 0xFFFFFF;
        window: 0x0F1012, 0xF4F4F6;
        doc: 0x101114, 0xFFFFFF;
        nav: 0x15161A, 0xF1F1F4;
        panel: 0x17181C, 0xFAFAFB;
        panel_2: 0x1B1C20, 0xF5F5F7;
        row: 0x1F2025, 0xEAEAEE;
        control: 0x26272D, 0xE1E2E7;
        control_hover: 0x33343B, 0xD3D4DB;
        line: 0x25262B, 0xE0E1E6;
        line_strong: 0x33343B, 0xC9CAD2;
        // Text
        text_strong: 0xEDEDF0, 0x17181C;
        text: 0xD6D7DC, 0x2C2D33;
        text_2: 0xB0B1B8, 0x4C4D56;
        text_3: 0x8E8F98, 0x5E5F69;
        text_off: 0x6F7078, 0x8E8F99;
        // States
        ember: 0xFF8B3E, 0xB54A08;
        ember_bg: 0x2B1C12, 0xFDEDE1;
        ember_text: 0xFFD9BF, 0x8A3A08;
        on_ember: 0x1B0F06, 0xFFFFFF;
        on_ember_soft: 0x4A2810, 0xFBE3D2;
        rose: 0xFF7B86, 0xBE2D3C;
        rose_bg: 0x2A1719, 0xFCEBED;
        rose_line: 0x5A2E33, 0xEDB9BE;
        rose_text: 0xFFB4BA, 0x9C2430;
        on_rose: 0x2B0A0E, 0xFFFFFF;
        sky: 0x74B7FF, 0x1A65B5;
        sky_bg: 0x132232, 0xE6F1FC;
        sky_text: 0xC5E0FF, 0x14508F;
        mint: 0x5AD6A4, 0x0C7049;
        mint_bg: 0x10281C, 0xE2F6EC;
        mint_line: 0x173A2C, 0xC4EBD8;
        mint_text: 0xBDF2D2, 0x0B5A3A;
        violet: 0xBBA2FF, 0x6A48C4;
        violet_bg: 0x211B33, 0xF0EBFC;
        violet_text: 0xD9CCFF, 0x4F32A0;
        yellow: 0xF2C66D, 0x7F5900;
        yellow_bg: 0x2A2412, 0xFBF2DA;
        grey: 0x9B9CA5, 0x5E5F69;
        grey_bg: 0x1F2025, 0xEAEAEE;
        // Lines of a diff
        added: 0x7EE0A8, 0x0C7049;
        removed: 0xFF9C9C, 0xB32C38;
    }

    /// A shadow, or the ground that dims what lies behind a dialog. A light window needs less.
    pub fn shade(alpha: u8) -> Color32 {
        Color32::from_black_alpha(if super::light() { alpha / 3 } else { alpha })
    }

    /// Ground of selected text.
    pub fn selection() -> Color32 {
        Color32::from_rgba_unmultiplied(116, 183, 255, if super::light() { 110 } else { 70 })
    }
}

static LIGHT: AtomicBool = AtomicBool::new(false);

/// The window shows the light colors.
pub fn light() -> bool {
    LIGHT.load(Ordering::Relaxed)
}

/// Show the dark or the light colors, or those macOS uses now.
pub fn set_theme(ctx: &egui::Context, theme: Theme) {
    let light = match theme {
        Theme::Dark => false,
        Theme::Light => true,
        Theme::System => ctx.system_theme() == Some(egui::Theme::Light),
    };
    if LIGHT.swap(light, Ordering::Relaxed) != light {
        apply_style(ctx);
        // Text laid out before keeps its colors.
        ctx.memory_mut(|m| m.caches = Default::default());
        ctx.request_repaint();
    }
}

/// Layout sizes (logical points).
pub mod size {
    pub const SIDEBAR: f32 = 264.0;
    pub const SIDEBAR_COLLAPSED: f32 = 48.0;
    pub const SIDEBAR_MIN: f32 = 220.0;
    pub const SIDEBAR_MAX: f32 = 420.0;
    pub const RIGHT_PANEL_MIN: f32 = 320.0;
    pub const RIGHT_PANEL_MAX: f32 = 640.0;
    /// Below this window width the sidebar collapses to an icon rail.
    pub const NARROW_WINDOW: f32 = 860.0;
    pub const PANEL_HEAD: f32 = 44.0;
    pub const RIGHT_PANEL: f32 = 380.0;
    /// The right panel's width while it shows the assistant (about 70 terminal columns); the
    /// other tabs keep their own width. Narrower than the minimum breaks Codex's screen.
    pub const ASSISTANT_PANEL: f32 = 560.0;
    pub const ASSISTANT_PANEL_MIN: f32 = 480.0;
    pub const TITLEBAR: f32 = 44.0;
    pub const TABS: f32 = 38.0;
    pub const SESSION_BAR: f32 = 34.0;
    pub const ROW: f32 = 28.0;
    /// Below this central width the right panel becomes an overlay.
    /// The worker drawer, wide enough for a conversation.
    pub const WORKER_PANEL: f32 = 560.0;
    pub const WORKER_PANEL_MIN: f32 = 400.0;
    pub const WORKER_PANEL_MAX: f32 = 960.0;
    pub const CENTER_MIN: f32 = 520.0;
    pub const RADIUS: u8 = 7;
    pub const RADIUS_SM: u8 = 5;
    pub const RADIUS_LG: u8 = 12;
}

/// Type sizes.
pub mod ty {
    pub const TITLE: f32 = 22.0;
    pub const PANEL_TITLE: f32 = 15.0;
    pub const BODY: f32 = 13.0;
    pub const SMALL: f32 = 12.0;
    pub const MONO: f32 = 12.5;
}

/// What a status means to the person. Always shown with an icon and words, never color alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Tone {
    /// Answer/approval needed: something only the person can do.
    Attention,
    /// Failed, needs recovery, or a stop confirmation.
    Recover,
    /// New result, AI summaries and suggestions.
    Info,
    /// Observed running, connected, passed.
    Running,
    /// I hold the input; drafts only on this computer.
    Direct,
    /// Needs a check: version mismatch, partial records, stale verification.
    Check,
    /// Waiting, held, disconnected (always with a reason).
    Waiting,
    /// Neutral label.
    Neutral,
}

impl Tone {
    pub fn fg(self) -> Color32 {
        match self {
            Tone::Attention => c::ember(),
            Tone::Recover => c::rose(),
            Tone::Info => c::sky(),
            Tone::Running => c::mint(),
            Tone::Direct => c::violet(),
            Tone::Check => c::yellow(),
            Tone::Waiting => c::grey(),
            Tone::Neutral => c::text_2(),
        }
    }
    pub fn bg(self) -> Color32 {
        match self {
            Tone::Attention => c::ember_bg(),
            Tone::Recover => c::rose_bg(),
            Tone::Info => c::sky_bg(),
            Tone::Running => c::mint_bg(),
            Tone::Direct => c::violet_bg(),
            Tone::Check => c::yellow_bg(),
            Tone::Waiting | Tone::Neutral => c::grey_bg(),
        }
    }
    pub fn icon(self) -> &'static str {
        match self {
            Tone::Attention => icons::HAND,
            Tone::Recover => icons::CIRCLE_ALERT,
            Tone::Info => icons::SPARKLES,
            Tone::Running => icons::CIRCLE_DOT,
            Tone::Direct => icons::KEYBOARD,
            Tone::Check => icons::TRIANGLE_ALERT,
            Tone::Waiting => icons::CIRCLE_PAUSE,
            Tone::Neutral => icons::CIRCLE,
        }
    }
}

static REDUCE_MOTION: AtomicBool = AtomicBool::new(false);

pub fn set_reduce_motion(v: bool) {
    REDUCE_MOTION.store(v, Ordering::Relaxed);
}

pub fn reduce_motion() -> bool {
    REDUCE_MOTION.load(Ordering::Relaxed)
}

// ---------------------------------------------------------------------------------------------
// Fonts

pub const FAMILY_MEDIUM: &str = "medium";
pub const FAMILY_SEMIBOLD: &str = "semibold";
pub const FAMILY_ICONS: &str = "icons";
pub const FAMILY_MONO_BOLD: &str = "mono-bold";

pub fn medium_family() -> FontFamily {
    FontFamily::Name(FAMILY_MEDIUM.into())
}
pub fn semibold_family() -> FontFamily {
    FontFamily::Name(FAMILY_SEMIBOLD.into())
}
pub fn icon_family() -> FontFamily {
    FontFamily::Name(FAMILY_ICONS.into())
}
pub fn mono_bold_family() -> FontFamily {
    FontFamily::Name(FAMILY_MONO_BOLD.into())
}

pub fn font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}
pub fn medium(size: f32) -> FontId {
    FontId::new(size, medium_family())
}
pub fn semibold(size: f32) -> FontId {
    FontId::new(size, semibold_family())
}
pub fn mono(size: f32) -> FontId {
    FontId::new(size, FontFamily::Monospace)
}
pub fn icon_font(size: f32) -> FontId {
    FontId::new(size, icon_family())
}

/// Korean (and other CJK) fallback from the system, memory-mapped so only used glyphs load.
/// Returns faces for regular, medium and semibold text (the same face when a font has one weight).
/// Symbols CLIs draw in terminals that neither JetBrains Mono nor the Korean font has
/// (Claude Code: ⏺ ✻ ⎿; spinners: ✳ ✢ ⠋), memory-mapped from the system. Missing files are
/// skipped.
fn system_symbol_fonts() -> Vec<FontData> {
    let candidates: &[&str] = &[
        // Monospace dingbats and arrows (✻ ✳ ✶ ✢ ❯ ✓ ✗ ★ ☐).
        "/System/Library/Fonts/Menlo.ttc",
        // Technical symbols and braille (⎿ ⠋).
        "/System/Library/Fonts/Apple Symbols.ttf",
        // Media symbols (⏺ ⏵ ⏸).
        "/System/Library/Fonts/Supplemental/STIXTwoMath.otf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
        "/usr/share/fonts/truetype/noto/NotoSansSymbols2-Regular.ttf",
    ];
    candidates.iter().filter_map(|path| map_font(std::path::Path::new(path))).collect()
}

fn map_font(path: &std::path::Path) -> Option<FontData> {
    let file = std::fs::File::open(path).ok()?;
    // SAFETY: installed font files are not modified while the app runs.
    let map = unsafe { memmap2::Mmap::map(&file) }.ok()?;
    Some(FontData::from_blob(Arc::new(map), 0))
}

/// Nerd Font icons that shell prompts draw (Apple logo, folder, git branch) sit in the Private
/// Use Area, which neither the bundled nor the system fonts cover. Use a Nerd Font the user
/// installed for their terminal; none installed means none here either.
fn installed_nerd_font() -> Option<FontData> {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let roots = [
        home.as_ref().map(|h| h.join("Library/Fonts")),
        Some("/Library/Fonts".into()),
        home.as_ref().map(|h| h.join(".local/share/fonts")),
        home.as_ref().map(|h| h.join(".fonts")),
        Some("/usr/local/share/fonts".into()),
        Some("/usr/share/fonts".into()),
    ];
    let entries = |dir: &std::path::Path| -> Vec<std::path::PathBuf> {
        std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect()
    };
    // Linux keeps fonts one folder down (`/usr/share/fonts/TTF/...`).
    let files: Vec<std::path::PathBuf> = roots
        .iter()
        .flatten()
        .flat_map(|root| entries(root))
        .flat_map(|p| if p.is_dir() { entries(&p) } else { vec![p] })
        .collect();
    let best = files
        .iter()
        .filter_map(|p| {
            let name = p.file_name()?.to_str()?;
            nerd_font_rank(name).map(|rank| (rank, name, p))
        })
        .min()?;
    map_font(best.2)
}

/// Every Nerd Font carries the same icons; the face decides their width. `Mono` faces fit them
/// to the family's cell, so JetBrains Mono's matches the bundled terminal font exactly. The
/// symbols-only `Mono` face is one em wide, wider than a cell. `None` for other fonts and styles.
fn nerd_font_rank(file_name: &str) -> Option<u8> {
    let name = file_name.replace(' ', "");
    let (stem, ext) = name.rsplit_once('.')?;
    if !matches!(ext.to_ascii_lowercase().as_str(), "ttf" | "otf") {
        return None;
    }
    // v3 names: `JetBrainsMonoNerdFontMono-Regular`; v2 names: `Sauce Code Pro Nerd Font Complete Mono`.
    let mono = stem.contains("NerdFontMono") || stem.ends_with("NerdFontCompleteMono");
    let regular = stem.ends_with("-Regular") || stem.ends_with("NerdFontComplete") || (mono && !stem.contains('-'));
    if !stem.contains("NerdFont") || !regular {
        return None;
    }
    let symbols = stem.starts_with("SymbolsNerdFont");
    Some(match (mono, symbols) {
        (true, false) if stem.starts_with("JetBrainsMono") => 0,
        (true, false) => 1,
        (true, true) => 2,
        (false, true) => 3,
        (false, false) => 4,
    })
}

fn system_cjk_fonts() -> Option<[FontData; 3]> {
    // (path, regular, medium, semibold) face indices.
    let candidates: &[(&str, u32, u32, u32)] = &[
        ("/System/Library/Fonts/AppleSDGothicNeo.ttc", 0, 2, 4),
        ("/System/Library/Fonts/Supplemental/AppleGothic.ttf", 0, 0, 0),
        ("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc", 1, 1, 1),
        ("/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc", 1, 1, 1),
        ("/usr/share/fonts/truetype/nanum/NanumGothic.ttf", 0, 0, 0),
    ];
    for (path, regular, medium, semibold) in candidates {
        let Ok(file) = std::fs::File::open(path) else { continue };
        // SAFETY: system font files are not modified while the app runs.
        let Ok(map) = (unsafe { memmap2::Mmap::map(&file) }) else { continue };
        let blob: Arc<dyn AsRef<[u8]> + Send + Sync> = Arc::new(map);
        let face = |i: u32| FontData::from_blob(blob.clone(), i);
        return Some([face(*regular), face(*medium), face(*semibold)]);
    }
    None
}

pub fn install_fonts(ctx: &egui::Context) {
    let mut defs = FontDefinitions::default();
    let add = |defs: &mut FontDefinitions, name: &str, bytes: &'static [u8]| {
        defs.font_data.insert(name.to_owned(), Arc::new(FontData::from_static(bytes)));
    };
    add(&mut defs, "Geist", include_bytes!("../../../assets/fonts/Geist-Regular.ttf"));
    add(&mut defs, "Geist-Medium", include_bytes!("../../../assets/fonts/Geist-Medium.ttf"));
    add(&mut defs, "Geist-SemiBold", include_bytes!("../../../assets/fonts/Geist-SemiBold.ttf"));
    add(&mut defs, "JetBrainsMono", include_bytes!("../../../assets/fonts/JetBrainsMono-Regular.ttf"));
    add(&mut defs, "JetBrainsMono-Bold", include_bytes!("../../../assets/fonts/JetBrainsMono-Bold.ttf"));
    defs.font_data.insert(
        "lucide".to_owned(),
        Arc::new(
            FontData::from_static(include_bytes!("../../../assets/fonts/lucide.ttf"))
                .tweak(egui::FontTweak { y_offset_factor: 0.08, ..Default::default() }),
        ),
    );
    add(&mut defs, "providers", include_bytes!("../../../assets/fonts/providers.ttf"));
    let cjk_faces = system_cjk_fonts().map(|[regular, medium, semibold]| {
        defs.font_data.insert("cjk".to_owned(), Arc::new(regular));
        defs.font_data.insert("cjk-medium".to_owned(), Arc::new(medium));
        defs.font_data.insert("cjk-semibold".to_owned(), Arc::new(semibold));
    });
    let cjk = cjk_faces.map(|_| "cjk".to_owned());
    let cjk_weight = |name: &str| cjk_faces.map(|_| name.to_owned());

    let defaults_prop = defs.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let defaults_mono = defs.families.get(&FontFamily::Monospace).cloned().unwrap_or_default();
    let chain = |first: &str, cjk: Option<String>| -> Vec<String> {
        let mut v = vec![first.to_owned()];
        v.extend(cjk);
        v.extend(defaults_prop.iter().cloned());
        v
    };
    let symbols: Vec<String> = system_symbol_fonts()
        .into_iter()
        .enumerate()
        .map(|(i, data)| {
            let name = format!("symbols-{i}");
            defs.font_data.insert(name.clone(), Arc::new(data));
            name
        })
        .collect();
    // Before the system symbols: STIX maps its own math glyphs to some of the same codepoints.
    let nerd = installed_nerd_font().map(|data| {
        defs.font_data.insert("nerd".to_owned(), Arc::new(data));
        "nerd".to_owned()
    });
    let mono_chain = |first: &str| -> Vec<String> {
        let mut v = vec![first.to_owned()];
        v.extend(cjk.clone());
        v.extend(nerd.clone());
        v.extend(symbols.iter().cloned());
        v.extend(defaults_mono.iter().cloned());
        v
    };
    defs.families.insert(FontFamily::Proportional, chain("Geist", cjk.clone()));
    defs.families.insert(medium_family(), chain("Geist-Medium", cjk_weight("cjk-medium")));
    defs.families.insert(semibold_family(), chain("Geist-SemiBold", cjk_weight("cjk-semibold")));
    defs.families.insert(FontFamily::Monospace, mono_chain("JetBrainsMono"));
    defs.families.insert(mono_bold_family(), mono_chain("JetBrainsMono-Bold"));
    defs.families.insert(icon_family(), vec!["lucide".to_owned(), "providers".to_owned()]);
    ctx.set_fonts(defs);
}

pub fn apply_style(ctx: &egui::Context) {
    ctx.set_theme(if light() { egui::Theme::Light } else { egui::Theme::Dark });
    ctx.global_style_mut(|style| {
        use egui::TextStyle;
        style.text_styles = [
            (TextStyle::Small, font(ty::SMALL)),
            (TextStyle::Body, font(ty::BODY)),
            (TextStyle::Button, font(ty::BODY)),
            (TextStyle::Heading, semibold(ty::TITLE)),
            (TextStyle::Monospace, mono(ty::MONO)),
        ]
        .into();
        let s = &mut style.spacing;
        s.item_spacing = Vec2::new(8.0, 6.0);
        s.button_padding = Vec2::new(10.0, 5.0);
        s.interact_size = Vec2::new(24.0, 26.0);
        s.menu_margin = Margin::same(6);
        s.window_margin = Margin::same(14);
        // A list stops at its edge instead of stretching past it and springing back.
        s.scroll.kinetic.rubber_band = false;
        let v = &mut style.visuals;
        v.dark_mode = !light();
        v.panel_fill = c::window();
        v.window_fill = c::panel();
        v.window_stroke = Stroke::new(1.0, c::line_strong());
        v.window_corner_radius = CornerRadius::same(size::RADIUS_LG);
        v.menu_corner_radius = CornerRadius::same(size::RADIUS);
        v.extreme_bg_color = c::terminal();
        v.faint_bg_color = c::panel();
        v.code_bg_color = c::row();
        v.text_edit_bg_color = Some(c::row());
        v.hyperlink_color = c::sky();
        v.warn_fg_color = c::yellow();
        v.error_fg_color = c::rose();
        v.selection.bg_fill = c::selection();
        v.selection.stroke = Stroke::new(1.0, c::text_strong());
        v.override_text_color = None;
        let w = &mut v.widgets;
        let base = CornerRadius::same(size::RADIUS_SM + 1);
        w.noninteractive.bg_fill = c::panel();
        w.noninteractive.weak_bg_fill = c::panel();
        w.noninteractive.bg_stroke = Stroke::new(1.0, c::line());
        w.noninteractive.fg_stroke = Stroke::new(1.0, c::text());
        w.noninteractive.corner_radius = base;
        w.inactive.bg_fill = c::control();
        w.inactive.weak_bg_fill = c::control();
        w.inactive.bg_stroke = Stroke::NONE;
        w.inactive.fg_stroke = Stroke::new(1.0, c::text());
        w.inactive.corner_radius = base;
        w.hovered.bg_fill = c::control_hover();
        w.hovered.weak_bg_fill = c::control_hover();
        w.hovered.bg_stroke = Stroke::NONE;
        w.hovered.fg_stroke = Stroke::new(1.0, c::text_strong());
        w.hovered.corner_radius = base;
        w.hovered.expansion = 0.0;
        w.active.bg_fill = c::line_strong();
        w.active.weak_bg_fill = c::line_strong();
        w.active.bg_stroke = Stroke::NONE;
        w.active.fg_stroke = Stroke::new(1.0, c::text_strong());
        w.active.corner_radius = base;
        w.active.expansion = 0.0;
        w.open = w.hovered;
    });
}

// ---------------------------------------------------------------------------------------------
// Small building blocks

pub fn icon(glyph: &str, size: f32, color: Color32) -> RichText {
    RichText::new(glyph).font(icon_font(size)).color(color)
}

/// Primary action: the only filled ember button in an area.
pub fn primary_button(ui: &mut Ui, text: &str) -> Response {
    let b = egui::Button::new(RichText::new(text).font(medium(ty::BODY)).color(c::on_ember()))
        .fill(c::ember())
        .corner_radius(CornerRadius::same(size::RADIUS_SM + 1))
        .min_size(Vec2::new(0.0, 28.0));
    ui.add(b)
}

/// Secondary action: grey ground.
pub fn secondary_button(ui: &mut Ui, text: &str) -> Response {
    let b = egui::Button::new(RichText::new(text).font(medium(ty::BODY)).color(c::text()))
        .fill(c::control())
        .corner_radius(CornerRadius::same(size::RADIUS_SM + 1))
        .min_size(Vec2::new(0.0, 28.0));
    ui.add(b)
}

/// Destructive confirmation (stop, remove).
pub fn danger_button(ui: &mut Ui, text: &str) -> Response {
    let b = egui::Button::new(RichText::new(text).font(medium(ty::BODY)).color(c::rose()))
        .fill(c::rose_bg())
        .corner_radius(CornerRadius::same(size::RADIUS_SM + 1))
        .min_size(Vec2::new(0.0, 28.0));
    ui.add(b)
}

/// Text-only button for low-emphasis actions.
pub fn link_button(ui: &mut Ui, text: &str) -> Response {
    ui.add(egui::Button::new(RichText::new(text).font(font(ty::SMALL)).color(c::text_2())).frame(false))
}

/// Icon-only button. Always give a tooltip: it is also the accessible name.
pub fn icon_button(ui: &mut Ui, glyph: &str, tooltip: &str) -> Response {
    let size = Vec2::splat(26.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let resp = resp.on_hover_text(tooltip);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tooltip));
    if ui.is_rect_visible(rect) {
        let hovered = resp.hovered() || resp.has_focus();
        if hovered {
            ui.painter().rect_filled(rect, CornerRadius::same(size::RADIUS_SM), c::control());
        }
        let color = if hovered { c::text_strong() } else { c::text_3() };
        ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, glyph, icon_font(14.0), color);
    }
    resp
}

/// Small rounded label with icon, colored by tone. Text is always present.
pub fn chip(ui: &mut Ui, tone: Tone, text: &str) -> Response {
    chip_with_icon(ui, tone, Some(tone.icon()), text)
}

pub fn chip_with_icon(ui: &mut Ui, tone: Tone, glyph: Option<&str>, text: &str) -> Response {
    let fg = tone.fg();
    egui::Frame::new()
        .fill(tone.bg())
        .corner_radius(CornerRadius::same(size::RADIUS_SM))
        .inner_margin(Margin::symmetric(7, 2))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.horizontal(|ui| {
                if let Some(g) = glyph {
                    ui.label(icon(g, 11.0, fg));
                }
                ui.label(RichText::new(text).font(medium(ty::SMALL)).color(fg));
            });
        })
        .response
}

/// Filled dot; `pulse` makes running state breathe like a wick (off with reduced motion).
pub fn status_dot(ui: &mut Ui, tone: Tone, pulse: bool) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
    let mut color = tone.fg();
    if pulse && !reduce_motion() {
        let t = ui.input(|i| i.time) as f32;
        let a = 0.55 + 0.45 * (t * 2.2).sin().abs();
        color = color.gamma_multiply(a);
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
    }
    ui.painter().circle_filled(rect.center(), 3.5, color);
    resp
}

/// Keyboard shortcut hint like ⌘K.
pub fn kbd(ui: &mut Ui, text: &str) -> Response {
    egui::Frame::new()
        .fill(c::control())
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(5, 1))
        .show(ui, |ui| ui.label(RichText::new(text).font(mono(11.0)).color(c::text_3())))
        .response
}

/// Muted section label used in sidebars and panels.
pub fn section_label(ui: &mut Ui, text: &str) -> Response {
    ui.label(RichText::new(text).font(medium(11.5)).color(c::text_3()))
}

/// Card-like grouped area on a panel.
pub fn card_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(c::panel())
        .corner_radius(CornerRadius::same(size::RADIUS + 1))
        .inner_margin(Margin::same(12))
}

/// One-line text with ellipsis and the full text on hover (long Korean names, paths).
pub fn truncated(ui: &mut Ui, text: impl Into<String>, font: FontId, color: Color32) -> Response {
    let text = text.into();
    let job = egui::text::LayoutJob::simple_singleline(text.clone(), font, color);
    let resp = ui.add(egui::Label::new(job).truncate());
    if resp.hovered() { resp.clone().on_hover_text(text) } else { resp }
}

/// One option of a [`segmented`] control: text, icon, or both. `name` is the accessible name.
pub struct Seg<'a> {
    pub text: Option<&'a str>,
    pub glyph: Option<&'a str>,
    pub name: &'a str,
}

impl<'a> Seg<'a> {
    pub fn text(text: &'a str) -> Self {
        Self { text: Some(text), glyph: None, name: text }
    }
    pub fn icon(glyph: &'a str, name: &'a str) -> Self {
        Self { text: None, glyph: Some(glyph), name }
    }
}

/// Segmented switch such as `전체 / ☆` or `세션 / 파일`. Returns the option clicked this frame.
pub fn segmented(ui: &mut Ui, items: &[Seg<'_>], selected: usize, height: f32) -> Option<usize> {
    let mut clicked = None;
    egui::Frame::new()
        .fill(c::row())
        .corner_radius(CornerRadius::same(size::RADIUS))
        .inner_margin(Margin::same(2))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            ui.horizontal(|ui| {
                for (i, it) in items.iter().enumerate() {
                    let on = i == selected;
                    let fg = if on { c::text_strong() } else { c::text_3() };
                    let galley = it.text.map(|t| ui.painter().layout_no_wrap(t.to_owned(), font(ty::SMALL), fg));
                    let w = match &galley {
                        Some(g) => g.size().x + 16.0,
                        None => 28.0,
                    };
                    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, height), Sense::click());
                    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Tab, true, on, it.name));
                    crate::terminal::verify::target(it.name, rect);
                    let hovered = resp.hovered() && !on;
                    if on {
                        ui.painter().rect_filled(rect, CornerRadius::same(size::RADIUS_SM), c::control_hover());
                    } else if hovered {
                        ui.painter().rect_filled(rect, CornerRadius::same(size::RADIUS_SM), c::control());
                    }
                    let fg = if hovered { c::text() } else { fg };
                    match galley {
                        Some(g) => {
                            let pos = rect.center() - g.size() / 2.0;
                            ui.painter().galley(pos, g, fg);
                        }
                        // The favorites filter shows a filled star while it is on.
                        None if on && it.glyph == Some(icons::STAR) => {
                            paint_star(ui.painter(), rect.center(), 6.5, fg);
                        }
                        None => {
                            let g = it.glyph.unwrap_or(icons::CIRCLE);
                            ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, g, icon_font(13.0), fg);
                        }
                    }
                    focus_ring(ui, &resp, CornerRadius::same(size::RADIUS_SM));
                    let resp = if it.text.is_none() { resp.on_hover_text(it.name) } else { resp };
                    if resp.clicked() {
                        clicked = Some(i);
                    }
                }
            });
        });
    clicked
}

/// Paint a filled five-point star (favorite projects, the active favorites filter).
pub fn paint_star(painter: &egui::Painter, center: Pos2, r: f32, fill: Color32) {
    let mut pts = Vec::with_capacity(10);
    for i in 0..10 {
        let a = -std::f32::consts::FRAC_PI_2 + i as f32 * std::f32::consts::PI / 5.0;
        let rr = if i % 2 == 0 { r } else { r * 0.45 };
        pts.push(Pos2::new(center.x + rr * a.cos(), center.y + rr * a.sin()));
    }
    // Convex fan from the center keeps the star shape without a concave polygon fill.
    for (i, p) in pts.iter().enumerate() {
        let tri = vec![center, *p, pts[(i + 1) % 10]];
        painter.add(egui::Shape::convex_polygon(tri, fill, Stroke::NONE));
    }
}

/// Search box with a leading magnifier, like the sidebar and palette fields.
pub fn search_field(ui: &mut Ui, text: &mut String, hint: &str, id: egui::Id, height: f32) -> Response {
    egui::Frame::new()
        .fill(c::row())
        .corner_radius(CornerRadius::same(size::RADIUS))
        .inner_margin(Margin::symmetric(9, 0))
        .show(ui, |ui| {
            ui.set_height(height);
            ui.spacing_mut().item_spacing.x = 7.0;
            ui.horizontal_centered(|ui| {
                ui.label(icon(icons::SEARCH, 13.0, c::text_3()));
                ui.add(
                    egui::TextEdit::singleline(text)
                        .id(id)
                        .frame(egui::Frame::NONE)
                        .margin(Margin::ZERO)
                        .font(font(12.5))
                        .text_color(c::text_strong())
                        .hint_text(RichText::new(hint).font(font(12.5)).color(c::text_3()))
                        .align(egui::Align2::LEFT_CENTER)
                        .min_size(Vec2::new(0.0, height))
                        .desired_width(f32::INFINITY),
                )
            })
            .inner
        })
        .inner
}

/// The same provider symbol is used in tabs, session lists and the CLI chooser.
pub fn tool_badge(ui: &mut Ui, tool: Tool, side: f32, bg: Color32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(side), Sense::hover());
    paint_tool_badge(ui.painter(), rect, tool, bg);
    resp
}

pub fn paint_tool_badge(painter: &egui::Painter, rect: egui::Rect, tool: Tool, bg: Color32) {
    painter.rect_filled(rect, CornerRadius::same(if rect.height() >= 28.0 { 7 } else { 4 }), bg);
    paint_tool_mark(painter, rect.center(), tool, rect.width().min(rect.height()) - 4.0);
}

pub fn paint_tool_mark(painter: &egui::Painter, center: Pos2, tool: Tool, size: f32) {
    let (mark, font, color) = match tool {
        Tool::Claude => (icons::CLAUDE, icon_font(size), c::claude()),
        Tool::Codex => (icons::CODEX, icon_font(size), c::codex()),
        Tool::Shell => ("$", FontId::new(size * 0.75, mono_bold_family()), c::text_strong()),
    };
    painter.text(center, egui::Align2::CENTER_CENTER, mark, font, color);
}

/// Visible keyboard focus: a light outline distinct from selection and running state.
pub fn focus_ring(ui: &Ui, resp: &Response, radius: CornerRadius) {
    if resp.has_focus() && ui.input(|i| !i.pointer.any_down()) {
        ui.painter().rect_stroke(
            resp.rect.expand(1.0),
            radius,
            Stroke::new(1.5, c::text_strong()),
            egui::StrokeKind::Outside,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{apply_style, nerd_font_rank};
    use egui::{Event, MouseWheelSource, MouseWheelUnit, Pos2, Rect, TouchPhase, Vec2};

    /// Where the content of a list is in each frame while two fingers push it by `push` on a
    /// trackpad, let go, and the system goes on with momentum. Offsets count from its start.
    fn pushed(content: Vec2, push: Vec2) -> Vec<Vec2> {
        let ctx = egui::Context::default();
        apply_style(&ctx);
        let wheel = |phase, source, delta| Event::MouseWheel {
            unit: MouseWheelUnit::Point,
            delta,
            phase,
            source,
            modifiers: egui::Modifiers::NONE,
        };
        let (fingers, momentum) = (MouseWheelSource::Trackpad, MouseWheelSource::Momentum);
        let mut offsets = Vec::new();
        for frame in 0..120 {
            let event = match frame {
                0 => Event::PointerMoved(Pos2::new(100.0, 100.0)),
                1 => wheel(TouchPhase::Start, fingers, Vec2::ZERO),
                2..20 => wheel(TouchPhase::Move, fingers, push),
                20 => wheel(TouchPhase::End, fingers, Vec2::ZERO),
                21 => wheel(TouchPhase::Start, momentum, Vec2::ZERO),
                22..50 => wheel(TouchPhase::Move, momentum, push * 0.8),
                50 => wheel(TouchPhase::End, momentum, Vec2::ZERO),
                _ => Event::PointerMoved(Pos2::new(100.0, 100.0)),
            };
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::splat(200.0))),
                time: Some(frame as f64 / 60.0),
                events: vec![event],
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                let drawn = egui::ScrollArea::both()
                    .auto_shrink([false, false])
                    .show(ui, |ui| ui.allocate_exact_size(content, egui::Sense::hover()).0.min);
                offsets.push(drawn.inner_rect.min - drawn.inner);
            });
            output.textures_delta.clear();
        }
        offsets
    }

    #[test]
    fn lists_stop_at_their_edges() {
        let (long, short) = (Vec2::splat(1000.0), Vec2::splat(50.0));
        for push in [Vec2::new(0.0, 30.0), Vec2::new(0.0, -30.0), Vec2::new(30.0, 0.0), Vec2::new(-30.0, 0.0)] {
            let offsets = pushed(long, push);
            let end = offsets.iter().fold(0.0_f32, |far, o| far.max(o.x).max(o.y));
            if push.x + push.y < 0.0 {
                assert!(end > 700.0, "{push}: it scrolls to its end, not {end}");
                let last = offsets.last().unwrap();
                assert!((last.x + last.y - end).abs() < 0.5, "{push}: {end} is past the end, it came back to {last}");
                assert!(offsets.windows(2).all(|w| w[1].x >= w[0].x && w[1].y >= w[0].y), "{push}: it moved back");
            }
            assert!(offsets.iter().all(|o| o.x >= 0.0 && o.y >= 0.0), "{push}: pulled past its start");
            // Nothing to scroll, nothing moves.
            let offsets = pushed(short, push);
            assert!(offsets.iter().all(|o| *o == Vec2::ZERO), "{push}: a short list moved");
        }
    }

    #[test]
    fn nerd_font_prefers_faces_whose_icons_fit_a_terminal_cell() {
        assert_eq!(nerd_font_rank("JetBrainsMonoNerdFontMono-Regular.ttf"), Some(0));
        assert_eq!(nerd_font_rank("JetBrainsMonoNLNerdFontMono-Regular.ttf"), Some(0));
        assert_eq!(nerd_font_rank("MesloLGSNerdFontMono-Regular.ttf"), Some(1));
        assert_eq!(nerd_font_rank("Sauce Code Pro Nerd Font Complete Mono.ttf"), Some(1));
        assert_eq!(nerd_font_rank("SymbolsNerdFontMono-Regular.ttf"), Some(2));
        assert_eq!(nerd_font_rank("SymbolsNerdFont-Regular.ttf"), Some(3));
        assert_eq!(nerd_font_rank("MesloLGSNerdFont-Regular.ttf"), Some(4));
        assert_eq!(nerd_font_rank("Sauce Code Pro Nerd Font Complete.ttf"), Some(4));
        assert_eq!(nerd_font_rank("JetBrainsMonoNerdFontMono-Bold.ttf"), None);
        assert_eq!(nerd_font_rank("JetBrainsMonoNerdFontPropo-Regular.ttf"), Some(4));
        assert_eq!(nerd_font_rank("JetBrainsMono-Regular.ttf"), None);
        assert_eq!(nerd_font_rank("SymbolsNerdFontMono-Regular.woff2"), None);
    }
}
