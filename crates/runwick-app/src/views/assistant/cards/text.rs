//! A card's text as this window draws it: every character visible, in its order.
//!
//! The host already drops what it knows draws nothing (its `assistant/cards/text.rs`), but only
//! the window knows its fonts and how egui lays them out. egui draws nothing for a character its
//! fonts lack inside a cluster (a Khmer letter after a sign that joins it to the one before), for
//! a mark it places on the letter before (U+0334 over an `a`), or for a space without width
//! (U+200B), and it shapes a run with a right-to-left letter backwards (`ש100` becomes `001ש`).
//! So before a text is laid out for the strip, every character that would not be drawn visibly
//! on its own place is replaced by its code point, `⟨U+0334⟩`, drawn apart from the text.
//!
//! "Visibly" is what egui's layout does with the app's fonts, not whether a font has the
//! character (they do have U+200D): a character keeps its place when, laid out alone, it is one
//! glyph that takes room and leaves ink (a space only room), and, laid out within its text, it
//! still does, in the text's order. Letters the fonts join into one (`fi`, `->`) are the only
//! exception, and only between ASCII letters and signs.

use crate::theme::c;
use egui::epaint::text::Glyph;
use egui::text::{Galley, LayoutJob, TextFormat, TextWrapping};
use egui::{Color32, FontFamily, FontId};
use std::collections::HashMap;
use std::sync::Arc;

/// A part of a text: characters drawn as they are, or one drawn as its code point.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece {
    Plain(String),
    Code(char),
}

/// What the strip worked out about characters and texts. The fonts do not change while the
/// window runs, so what a character does alone is kept; a text is kept while it is shown.
#[derive(Default)]
pub struct Memo {
    alone: HashMap<(FontFamily, char), bool>,
    now: HashMap<(FontFamily, String), Arc<[Piece]>>,
    before: HashMap<(FontFamily, String), Arc<[Piece]>>,
}

impl Memo {
    /// Forget the texts that were not shown since the last call.
    pub fn next_frame(&mut self) {
        self.before = std::mem::take(&mut self.now);
    }

    /// `text` as the strip draws it in `font`.
    pub fn pieces(&mut self, ctx: &egui::Context, text: &str, font: &FontId) -> Arc<[Piece]> {
        let key = (font.family.clone(), text.to_string());
        if let Some(known) = self.now.get(&key) {
            return known.clone();
        }
        let pieces = match self.before.remove(&key) {
            Some(known) => known,
            None => self.work_out(ctx, text, font).into(),
        };
        self.now.insert(key, pieces.clone());
        pieces
    }

    fn work_out(&mut self, ctx: &egui::Context, text: &str, font: &FontId) -> Vec<Piece> {
        let chars: Vec<char> = text.chars().collect();
        let mut coded: Vec<bool> = chars.iter().map(|c| !self.stands_alone(ctx, *c, font)).collect();
        // Within the text a character can still disappear into the one before it, and a run can
        // turn around. Each round codes more.
        for _ in 0..4 {
            let pieces = split(&chars, &coded);
            let galley =
                ctx.fonts_mut(|f| f.layout_job(job(&pieces, font, Color32::WHITE, TextWrapping::no_max_width())));
            match hidden(&galley, &pieces) {
                Some(list) if list.is_empty() => return pieces,
                Some(list) => list.into_iter().for_each(|i| coded[i] = true),
                // Out of order: what egui shapes differently is not ASCII.
                None => chars.iter().zip(&mut coded).for_each(|(c, code)| *code |= !c.is_ascii()),
            }
        }
        // Still not drawn as it is: the codes of all but the spaces.
        let coded: Vec<bool> = chars.iter().map(|c| !matches!(c, ' ' | '\t' | '\n')).collect();
        split(&chars, &coded)
    }

    /// Whether `c` laid out by itself is one glyph that takes room and leaves ink (or is a
    /// space). Never a control character, a character of a right-to-left script (egui turns the
    /// run around), or one that joins the next character into its cluster.
    fn stands_alone(&mut self, ctx: &egui::Context, c: char, font: &FontId) -> bool {
        if matches!(c, ' ' | '\t' | '\n') {
            return true;
        }
        if c.is_control() || runs_leftward(c) || prepends(c) {
            return false;
        }
        *self.alone.entry((font.family.clone(), c)).or_insert_with(|| {
            ctx.fonts_mut(|f| {
                f.has_glyph(font, c) && {
                    let galley = f.layout_no_wrap(c.to_string(), font.clone(), Color32::WHITE);
                    let glyphs: Vec<&Glyph> = galley.rows.iter().flat_map(|r| r.glyphs.iter()).collect();
                    matches!(glyphs.as_slice(), [g] if draws(g, c))
                }
            })
        })
    }
}

/// How `pieces` are drawn: the text in `font` and `color`, each code a little smaller in the
/// monospace font, dimmed, on a ground of its own (a code written in the text itself looks
/// different).
pub fn job(pieces: &[Piece], font: &FontId, color: Color32, wrap: TextWrapping) -> LayoutJob {
    let mut job = LayoutJob { wrap, ..Default::default() };
    let plain = TextFormat::simple(font.clone(), color);
    let code = TextFormat {
        font_id: FontId::monospace((font.size * 0.88).round()),
        color: c::text_2(),
        background: c::control(),
        ..Default::default()
    };
    for piece in pieces {
        match piece {
            Piece::Plain(s) => job.append(s, 0.0, plain.clone()),
            Piece::Code(ch) => job.append(&format!("⟨U+{:04X}⟩", u32::from(*ch)), 0.0, code.clone()),
        }
    }
    job
}

/// The characters with the given ones coded.
fn split(chars: &[char], coded: &[bool]) -> Vec<Piece> {
    let mut pieces = Vec::new();
    let mut plain = String::new();
    for (c, code) in chars.iter().zip(coded) {
        if *code {
            if !plain.is_empty() {
                pieces.push(Piece::Plain(std::mem::take(&mut plain)));
            }
            pieces.push(Piece::Code(*c));
        } else {
            plain.push(*c);
        }
    }
    if !plain.is_empty() {
        pieces.push(Piece::Plain(plain));
    }
    pieces
}

/// The characters of the text (by their index in it) that `galley` does not draw visibly, or
/// `None` when it does not draw them in order (or a code is not visible either).
fn hidden(galley: &Galley, pieces: &[Piece]) -> Option<Vec<usize>> {
    // Each character of the job: its own index in the text, or `None` for those of a code.
    let mut drawn: Vec<(char, Option<usize>)> = Vec::new();
    let mut at = 0;
    for piece in pieces {
        match piece {
            Piece::Plain(s) => drawn.extend(s.chars().map(|c| {
                at += 1;
                (c, Some(at - 1))
            })),
            Piece::Code(ch) => {
                drawn.extend(format!("⟨U+{:04X}⟩", u32::from(*ch)).chars().map(|c| (c, None)));
                at += 1;
            }
        }
    }
    drawn.retain(|(c, _)| *c != '\n');
    let glyphs: Vec<&Glyph> = galley.rows.iter().flat_map(|r| r.glyphs.iter()).collect();
    if glyphs.len() != drawn.len() {
        return None;
    }
    let mut out = Vec::new();
    for (i, (g, (c, owner))) in glyphs.iter().zip(&drawn).enumerate() {
        if g.advance_width > 0.0 && g.chr != *c {
            return None;
        }
        if draws(g, *c) {
            continue;
        }
        let ascii =
            |j: Option<usize>| j.and_then(|j| drawn.get(j)).is_some_and(|(c, o)| o.is_some() && c.is_ascii_graphic());
        let before = i.checked_sub(1);
        // `fi`, `->`: one glyph of two ASCII characters, drawn by the first or by the second.
        let joined = c.is_ascii_graphic()
            && (ascii(before) || ascii(Some(i + 1)) && before.is_none_or(|b| drawn[b].0.is_ascii()));
        match owner {
            Some(_) if joined => {}
            Some(own) => out.push(*own),
            None => return None,
        }
    }
    Some(out)
}

/// The glyph takes room and leaves ink; a space only needs the room.
fn draws(g: &Glyph, c: char) -> bool {
    g.advance_width > 0.0 && (c.is_whitespace() || !g.uv_rect.is_nothing())
}

/// The areas Unicode keeps for scripts written from right to left (as the host's filter has
/// them). egui shapes a run with any of them backwards, digits and all.
fn runs_leftward(c: char) -> bool {
    matches!(
        c,
        '\u{590}'..='\u{8ff}'
            | '\u{fb1d}'..='\u{fdff}'
            | '\u{fe70}'..='\u{fefe}'
            | '\u{10800}'..='\u{10fff}'
            | '\u{1e800}'..='\u{1efff}'
    )
}

/// Characters that make one cluster with the character after them (Unicode's `Prepend`), so
/// that one could be drawn by their glyph.
fn prepends(c: char) -> bool {
    matches!(
        c,
        '\u{600}'..='\u{605}'
            | '\u{6dd}'
            | '\u{70f}'
            | '\u{890}'..='\u{891}'
            | '\u{8e2}'
            | '\u{d4e}'
            | '\u{110bd}'
            | '\u{110cd}'
            | '\u{111c2}'..='\u{111c3}'
            | '\u{1193f}'
            | '\u{11941}'
            | '\u{11a3a}'
            | '\u{11a84}'..='\u{11a89}'
            | '\u{11d46}'
            | '\u{11f02}'
            | '\u{113d1}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{self, font, mono};

    /// A context with the fonts the app installs, in effect.
    fn fonts() -> egui::Context {
        let ctx = egui::Context::default();
        theme::install_fonts(&ctx);
        ctx.run_ui(egui::RawInput::default(), |_| {}).textures_delta.clear();
        ctx
    }

    /// What a code piece stands for, put back: the text again when nothing was lost or moved.
    fn restored(pieces: &[Piece]) -> String {
        pieces
            .iter()
            .map(|p| match p {
                Piece::Plain(s) => s.clone(),
                Piece::Code(c) => c.to_string(),
            })
            .collect()
    }

    /// Lay out `text` as the strip does and check that every character of what is drawn takes
    /// room and leaves ink (or is a space), in the order of the text.
    fn drawn(ctx: &egui::Context, memo: &mut Memo, text: &str, font: &FontId) -> Vec<Piece> {
        let pieces = memo.pieces(ctx, text, font);
        assert_eq!(restored(&pieces), text, "{text:?}: nothing dropped, nothing moved");
        let job = job(&pieces, font, Color32::WHITE, TextWrapping::no_max_width());
        let shown = job.text.clone();
        let galley = ctx.fonts_mut(|f| f.layout_job(job));
        let mut chars = shown.chars().filter(|c| *c != '\n');
        for row in &galley.rows {
            let mut x = f32::NEG_INFINITY;
            for g in &row.glyphs {
                let c =
                    chars.next().unwrap_or_else(|| panic!("{text:?} drawn as {shown:?}: more glyphs than characters"));
                assert_eq!(g.chr, c, "{text:?} drawn as {shown:?}: in the order of the text");
                assert!(g.advance_width > 0.0, "{text:?}: U+{:04X} takes no room in {shown:?}", u32::from(c));
                assert!(
                    c.is_whitespace() || !g.uv_rect.is_nothing(),
                    "{text:?}: U+{:04X} leaves no ink in {shown:?}",
                    u32::from(c)
                );
                assert!(g.pos.x > x, "{text:?} drawn as {shown:?}: left to right");
                x = g.pos.x;
            }
        }
        assert_eq!(chars.next(), None, "{text:?} drawn as {shown:?}: a glyph for every character");
        pieces.to_vec()
    }

    fn codes(pieces: &[Piece]) -> Vec<char> {
        pieces
            .iter()
            .filter_map(|p| match p {
                Piece::Code(c) => Some(*c),
                Piece::Plain(_) => None,
            })
            .collect()
    }

    #[test]
    fn a_khmer_cluster_shows_every_character() {
        let ctx = fonts();
        let mut memo = Memo::default();
        // In egui this is one box that hides the letters standing in it.
        let text = "\u{1780}\u{17d2}\u{1781}\u{17d2}\u{1782}\u{17d2}\u{1783}\u{17c1} 끝";
        for font in [font(12.5), mono(12.0)] {
            let pieces = drawn(&ctx, &mut memo, text, &font);
            assert_eq!(codes(&pieces).len(), 8, "every Khmer character is shown: {pieces:?}");
            assert_eq!(pieces.last(), Some(&Piece::Plain(" 끝".into())));
        }
    }

    #[test]
    fn a_mark_drawn_over_a_letter_is_shown_as_its_code() {
        let ctx = fonts();
        let mut memo = Memo::default();
        for font in [font(12.5), mono(12.0)] {
            // The monospace font has the mark, and draws it on top of the `a`.
            let pieces = drawn(&ctx, &mut memo, "a\u{334}b", &font);
            assert_eq!(pieces, [Piece::Plain("a".into()), Piece::Code('\u{334}'), Piece::Plain("b".into())]);
        }
        let pieces = drawn(&ctx, &mut memo, "❤\u{fe0f} か\u{309a}", &font(12.5));
        assert_eq!(codes(&pieces), ['\u{fe0f}', '\u{309a}'], "forms and voicing marks draw nothing of their own");
    }

    #[test]
    fn a_character_drawn_into_the_one_before_it_is_shown_as_its_code() {
        let ctx = fonts();
        let mut memo = Memo::default();
        // Each is drawn alone; together the fonts draw one glyph, and nothing for the second.
        for (text, second) in [("🇰🇷", '🇷'), ("\u{1100}\u{1161}", '\u{1161}')] {
            let pieces = drawn(&ctx, &mut memo, text, &font(12.5));
            let first = text.chars().next().unwrap().to_string();
            assert_eq!(pieces, [Piece::Plain(first), Piece::Code(second)], "{text:?}");
        }
    }

    #[test]
    fn right_to_left_text_keeps_its_order() {
        let ctx = fonts();
        let mut memo = Memo::default();
        for font in [font(12.5), mono(12.0)] {
            // egui shapes `ש100` from right to left and would draw `001ש`.
            let pieces = drawn(&ctx, &mut memo, "보내기 ש100", &font);
            assert_eq!(pieces, [Piece::Plain("보내기 ".into()), Piece::Code('ש'), Piece::Plain("100".into())]);
        }
    }

    #[test]
    fn zero_width_spaces_show_codes_not_an_empty_line() {
        let ctx = fonts();
        let mut memo = Memo::default();
        for font in [font(12.5), mono(12.0)] {
            let pieces = drawn(&ctx, &mut memo, "\u{200b}\u{200b}\u{200b}", &font);
            assert_eq!(codes(&pieces), ['\u{200b}'; 3]);
            let galley = ctx.fonts_mut(|f| f.layout_job(job(&pieces, &font, Color32::WHITE, TextWrapping::default())));
            assert!(galley.size().x > 20.0, "the line is not empty");
        }
        // Each joiner, blank letter and blank pattern too, whatever the fonts say they have.
        let pieces = drawn(&ctx, &mut memo, "a\u{200d}b\u{3164}c\u{2800}d\r", &mono(12.0));
        assert_eq!(codes(&pieces), ['\u{200d}', '\u{3164}', '\u{2800}', '\r']);
    }

    #[test]
    fn ordinary_text_is_drawn_as_it_is() {
        let ctx = fonts();
        let mut memo = Memo::default();
        for text in ["프로젝트 ‘빌드’를 등록해요 (~/src/app)", "é ё 文 😀 10\u{a0}000 a\tb", "줄 하나\n줄 둘", ""]
        {
            for font in [font(12.5), mono(12.0)] {
                let pieces = drawn(&ctx, &mut memo, text, &font);
                assert!(codes(&pieces).is_empty(), "{text:?}: {pieces:?}");
            }
        }
        // Ligatures draw two letters as one: they are not hidden.
        let pieces = memo.pieces(&ctx, "fi -> != ffl", &font(12.5));
        assert_eq!(&*pieces, [Piece::Plain("fi -> != ffl".into())]);
        let pieces = memo.pieces(&ctx, "fi -> != ffl", &mono(12.0));
        assert_eq!(&*pieces, [Piece::Plain("fi -> != ffl".into())]);
    }
}
