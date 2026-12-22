//! Pictures that go with a message: pasted into the box or dropped on the window. They are read
//! and made smaller away from the UI thread, and stay in the box until the message is sent.

use super::composer::round_button;
use crate::theme::{c, font, icon};
use crate::{App, icons};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use egui::{Align2, Color32, ColorImage, Context, CornerRadius, Rect, Sense, Stroke, StrokeKind, TextureHandle, Vec2};
use egui::{UiBuilder, pos2, vec2};
use image::imageops::FilterType;
use image::{DynamicImage, ImageFormat, ImageReader, RgbaImage};
use runwick_core::api::chat::{ChatImage, MAX_IMAGES_TOTAL};
use runwick_core::api::sessions::SessionId;
use std::fs::File;
use std::io::{BufReader, Cursor, Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The longest side the models see; more only makes the message larger.
const LONGEST: u32 = 2576;
const THUMB: f32 = 48.0;
/// Of the row above the text, with the space below it.
pub const ROW: f32 = THUMB + 10.0;
const UNREADABLE: &str = "이미지를 읽지 못했어요";
const TOO_LARGE: &str = "이미지가 너무 커요. 합쳐서 11MB까지 보낼 수 있어요";

/// A picture in the box.
pub struct Attached {
    pub image: ChatImage,
    name: String,
    /// Not for a kind of file the window does not draw.
    thumb: Option<TextureHandle>,
}

impl Attached {
    fn new(ctx: &Context, name: &str, image: ChatImage, small: Option<ColorImage>) -> Self {
        let thumb = small.map(|p| ctx.load_texture(format!("attached:{name}"), p, Default::default()));
        Self { image, name: name.into(), thumb }
    }
}

type Picture = (ChatImage, Option<ColorImage>);

fn encoded(media_type: &str, bytes: &[u8]) -> ChatImage {
    ChatImage { media_type: media_type.into(), data: STANDARD.encode(bytes) }
}

fn small(image: &DynamicImage) -> ColorImage {
    let side = 2 * THUMB as u32;
    // `thumbnail` would make a smaller picture larger.
    let small = if image.width().max(image.height()) > side { image.thumbnail(side, side) } else { image.clone() };
    let size = [small.width() as usize, small.height() as usize];
    ColorImage::from_rgba_unmultiplied(size, small.into_rgba8().as_raw())
}

fn fitted(image: DynamicImage) -> Result<Picture, String> {
    let image = match image.width().max(image.height()) > LONGEST {
        true => image.resize(LONGEST, LONGEST, FilterType::CatmullRom),
        false => image,
    };
    let mut bytes = Cursor::new(Vec::new());
    image.write_to(&mut bytes, ImageFormat::Png).map_err(|e| format!("{UNREADABLE}: {e}"))?;
    Ok((encoded("image/png", bytes.get_ref()), Some(small(&image))))
}

/// A picture from the clipboard.
fn from_pixels(pixels: &ColorImage) -> Result<Picture, String> {
    let [w, h] = pixels.size.map(|n| n as u32);
    let bytes = pixels.pixels.iter().flat_map(Color32::to_srgba_unmultiplied).collect();
    let image = RgbaImage::from_raw(w, h, bytes).filter(|i| !i.is_empty()).ok_or(UNREADABLE)?;
    fitted(DynamicImage::ImageRgba8(image))
}

/// What kind of picture a file is, by how it begins and not by its name.
fn kind(start: &[u8]) -> Option<&'static str> {
    match start {
        [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', ..] => Some("image/png"),
        [0xff, 0xd8, 0xff, ..] => Some("image/jpeg"),
        [b'G', b'I', b'F', b'8', b'7' | b'9', b'a', ..] => Some("image/gif"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some("image/webp"),
        _ => None,
    }
}

/// `None` for a file that is no picture. A picture that need not be smaller keeps its bytes.
fn from_file(path: &Path) -> Result<Option<Picture>, String> {
    let failed = |e: std::io::Error| format!("파일을 읽지 못했어요: {e}");
    // Opening a pipe would wait for whoever writes to it.
    if !std::fs::metadata(path).map_err(failed)?.is_file() {
        return Ok(None);
    }
    let mut file = BufReader::new(File::open(path).map_err(failed)?);
    let mut start = Vec::new();
    file.by_ref().take(12).read_to_end(&mut start).map_err(failed)?;
    let Some(kind) = kind(&start) else { return Ok(None) };
    file.rewind().map_err(failed)?;
    let mut thumb = None;
    if kind == "image/png" {
        // The reader has a limit for what the picture takes in memory.
        let decoded = ImageReader::with_format(&mut file, ImageFormat::Png).decode();
        let image = decoded.map_err(|e| format!("{UNREADABLE}: {e}"))?;
        if image.width().max(image.height()) > LONGEST {
            return fitted(image).map(Some);
        }
        thumb = Some(small(&image));
        file.rewind().map_err(failed)?;
    }
    let mut bytes = Vec::new();
    file.take(MAX_IMAGES_TOTAL as u64 + 1).read_to_end(&mut bytes).map_err(failed)?;
    if bytes.len() > MAX_IMAGES_TOTAL {
        return Err(TOO_LARGE.into());
    }
    Ok(Some((encoded(kind, &bytes), thumb)))
}

/// What came of a paste or a drop.
#[derive(Default)]
struct Got {
    images: Vec<Attached>,
    /// Of files that are no pictures.
    paths: Vec<String>,
    failed: Option<String>,
}

/// Do `work` away from the UI thread and put what comes of it into the box of `session`. The
/// message waits for it.
fn attach(app: &mut App, session: SessionId, work: impl FnOnce(&Context) -> Got + Send + 'static) {
    app.feat.assistant.chat.chats.entry(session).or_default().preparing += 1;
    app.hub.work(move |ctx| {
        // A picture that breaks the decoder must not leave the box waiting for good.
        let work = std::panic::AssertUnwindSafe(|| work(ctx));
        let got = std::panic::catch_unwind(work)
            .unwrap_or_else(|_| Got { failed: Some(UNREADABLE.into()), ..Got::default() });
        Box::new(move |app| {
            if let Some(chat) = app.feat.assistant.chat.chats.get_mut(&session) {
                chat.preparing = chat.preparing.saturating_sub(1);
                chat.images.extend(got.images);
            }
            if !got.paths.is_empty() {
                super::insert(app, session, &got.paths.join("\n"));
            }
            if let Some(text) = got.failed {
                app.toast_error(&text);
            }
        })
    });
}

/// Pictures pasted while the box has the keyboard.
pub fn take_pasted(ui: &egui::Ui) -> Vec<Arc<ColorImage>> {
    let mut pasted = Vec::new();
    ui.input_mut(|i| {
        i.events.retain(|event| match event {
            egui::Event::PasteImage(image) => {
                pasted.push(image.clone());
                false
            }
            _ => true,
        });
    });
    pasted
}

pub fn paste(app: &mut App, session: SessionId, pasted: Vec<Arc<ColorImage>>) {
    if pasted.is_empty() {
        return;
    }
    attach(app, session, move |ctx| {
        let mut got = Got::default();
        for pixels in pasted {
            match from_pixels(&pixels) {
                Ok((image, small)) => got.images.push(Attached::new(ctx, "붙여 넣은 이미지", image, small)),
                Err(e) => got.failed = Some(e),
            }
        }
        got
    });
}

/// Files dropped on the window go to the chat that has the keyboard, else to the only one on
/// screen: where they were dropped is not known. False when there is no chat to take them.
pub fn drop_files(app: &mut App, ctx: &Context, files: Vec<PathBuf>) -> bool {
    let now = ctx.cumulative_frame_nr();
    let shown = |drawn: Option<u64>| drawn.is_some_and(|n| n + 1 >= now);
    let chats = &app.feat.assistant.chat.chats;
    let mut on_screen = chats.iter().filter(|(_, chat)| shown(chat.drawn));
    let session = match on_screen.clone().find(|(_, chat)| chat.focused) {
        Some((id, _)) => *id,
        None => match (on_screen.next(), on_screen.next()) {
            (None, _) => return false,
            (Some((id, _)), None) => *id,
            _ => {
                app.toast_info("파일을 받을 채팅의 입력창을 먼저 눌러 주세요");
                return true;
            }
        },
    };
    super::focus(app, session);
    attach(app, session, move |ctx| {
        let mut got = Got::default();
        for path in files {
            match from_file(&path) {
                Ok(Some((image, small))) => {
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    got.images.push(Attached::new(ctx, &name, image, small));
                }
                Ok(None) => got.paths.push(path.to_string_lossy().into()),
                Err(e) => got.failed = Some(e),
            }
        }
        got
    });
    true
}

/// The pictures in one row that scrolls sideways, each with a button that takes it out.
pub fn show(ui: &mut egui::Ui, rect: Rect, images: &mut Vec<Attached>) {
    let mut out = None;
    ui.scope_builder(UiBuilder::new().max_rect(rect).id_salt("images"), |ui| {
        egui::ScrollArea::horizontal().auto_shrink([false, false]).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                for (n, attached) in images.iter().enumerate() {
                    if ui.push_id(n, |ui| one(ui, n, attached)).inner {
                        out = Some(n);
                    }
                }
            });
        });
    });
    if let Some(n) = out {
        images.remove(n);
    }
}

fn one(ui: &mut egui::Ui, n: usize, attached: &Attached) -> bool {
    let width = if attached.thumb.is_some() { THUMB } else { 150.0 };
    let (rect, response) = ui.allocate_exact_size(vec2(width, THUMB), Sense::hover());
    let round = CornerRadius::same(6);
    ui.painter().rect_filled(rect, round, c::CONTROL);
    if let Some(thumb) = &attached.thumb {
        let size = thumb.size_vec2();
        let size = size * (THUMB / size.max_elem()).min(1.0);
        egui::Image::new((thumb.id(), size))
            .corner_radius(round)
            .paint_at(ui, Rect::from_center_size(rect.center(), size));
    } else {
        let at = Rect::from_min_max(pos2(rect.left() + 8.0, rect.top()), pos2(rect.right() - 24.0, rect.bottom()));
        ui.scope_builder(
            UiBuilder::new().max_rect(at).layout(egui::Layout::left_to_right(egui::Align::Center)),
            |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(icon(icons::FILE, 14.0, c::TEXT_3));
                let name = egui::RichText::new(&attached.name).font(font(12.0)).color(c::TEXT_2);
                ui.add(egui::Label::new(name).truncate());
            },
        );
    }
    ui.painter().rect_stroke(rect, round, Stroke::new(1.0, c::LINE_STRONG), StrokeKind::Inside);
    response.on_hover_text(&attached.name);
    let at = Align2::RIGHT_TOP.anchor_size(rect.right_top() + vec2(-3.0, 3.0), Vec2::splat(16.0));
    round_button(ui, at, &format!("assistant:chat:image:{n}"), icons::X, "이미지 빼기", true, false)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn attached(ctx: &Context) -> Attached {
        let (image, small) = from_pixels(&ColorImage::filled([4, 4], Color32::RED)).unwrap();
        Attached::new(ctx, "red", image, small)
    }

    fn decoded(image: &ChatImage) -> DynamicImage {
        assert_eq!(image.media_type, "image/png");
        image::load_from_memory(&STANDARD.decode(&image.data).unwrap()).unwrap()
    }

    fn folder() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("runwick-images-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        dir
    }

    #[test]
    fn a_large_picture_is_made_smaller() {
        let size = |w, h| {
            let (image, thumb) = from_pixels(&ColorImage::filled([w, h], Color32::from_rgb(1, 2, 3))).unwrap();
            assert!(thumb.unwrap().size.iter().max() <= Some(&96));
            let image = decoded(&image);
            assert_eq!(image.to_rgba8().get_pixel(0, 0).0, [1, 2, 3, 255]);
            (image.width(), image.height())
        };
        assert_eq!(size(3000, 2000), (2576, 1717));
        assert_eq!(size(800, 600), (800, 600));
        assert_eq!(size(20, 10), (20, 10));
        assert!(from_pixels(&ColorImage::filled([0, 0], Color32::RED)).is_err());
    }

    #[test]
    fn a_file_is_known_by_its_content() {
        let dir = folder();
        let file = |name: &str, bytes: &[u8]| {
            let path = dir.join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        };
        let png = STANDARD.decode(from_pixels(&ColorImage::filled([8, 8], Color32::RED)).unwrap().0.data).unwrap();
        let (image, thumb) = from_file(&file("a.txt", &png)).unwrap().unwrap();
        assert_eq!((image, thumb.unwrap().size), (encoded("image/png", &png), [8, 8]));
        assert!(from_file(&file("b.png", b"only text")).unwrap().is_none());
        assert!(from_file(&file("empty.png", b"")).unwrap().is_none());
        let jpeg = [0xff, 0xd8, 0xff, 0xe0, 1, 2, 3];
        let (image, thumb) = from_file(&file("c", &jpeg)).unwrap().unwrap();
        assert!(image == encoded("image/jpeg", &jpeg) && thumb.is_none());
        assert!(from_file(&file("cut.png", &png[..20])).is_err());
        assert!(from_file(&dir.join("none.png")).is_err());

        let mut large = jpeg.to_vec();
        large.resize(MAX_IMAGES_TOTAL + 1, 0);
        assert_eq!(from_file(&file("large.jpg", &large)).unwrap_err(), TOO_LARGE);
        let wide = RgbaImage::from_pixel(3000, 10, image::Rgba([9, 9, 9, 255]));
        wide.save_with_format(dir.join("wide"), ImageFormat::Png).unwrap();
        assert_eq!(decoded(&from_file(&dir.join("wide")).unwrap().unwrap().0).width(), LONGEST);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
