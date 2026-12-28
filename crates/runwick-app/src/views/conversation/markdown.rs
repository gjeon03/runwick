//! An answer as selectable native blocks: paragraphs, list items, tables, code, quotes.
//! Parsing a message never resolves a URL or fetches an image.
mod draw;
pub(crate) use draw::copy_button;

use crate::theme::{self, c};
use egui::cache::{ComputerMut, FrameCache};
use egui::text::{LayoutJob, TextFormat};
use pulldown_cmark::{Alignment, Event, Options, Parser, Tag, TagEnd};
use std::sync::Arc;

/// Quotes inside quotes are drawn this deep; deeper ones join the last.
const QUOTES: usize = 4;
/// A table with more cells than this is shown as its source.
const CELLS: usize = 2000;

pub(crate) fn show(ui: &mut egui::Ui, text: &str) {
    let blocks = ui.ctx().memory_mut(|m| m.caches.cache::<FrameCache<Arc<[Block]>, Markdown>>().get(text).clone());
    draw::blocks(ui, &blocks);
}

/// A part of an answer below the one before it, `depth` lists deep.
#[derive(Debug)]
struct Block {
    depth: usize,
    kind: Kind,
}

#[derive(Debug)]
enum Kind {
    /// A paragraph, a heading, or the first lines of a list item with its marker.
    Text {
        job: Arc<LayoutJob>,
        heading: bool,
        marker: Option<Marker>,
    },
    Code(Arc<LayoutJob>),
    Table(Table),
    Quote(Vec<Block>),
    Rule,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Marker {
    Bullet,
    Number(u64),
    Task(bool),
}

#[derive(Debug)]
struct Table {
    align: Vec<Alignment>,
    /// The first row is the head. A row may have fewer cells than the head.
    rows: Vec<Vec<LayoutJob>>,
}

#[derive(Default)]
struct Markdown;

impl ComputerMut<&str, Arc<[Block]>> for Markdown {
    fn compute(&mut self, text: &str) -> Arc<[Block]> {
        parse(text).into()
    }
}

fn parse(text: &str) -> Vec<Block> {
    let options = Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS | Options::ENABLE_STRIKETHROUGH;
    let mut page = Page::default();
    for (event, range) in Parser::new_ext(text, options).into_offset_iter() {
        page.event(event, &text[range]);
    }
    page.finish()
}

/// The blocks read so far, and what is open around the next text.
#[derive(Default)]
struct Page {
    blocks: Vec<Block>,
    /// What stood around each open quote: its blocks and lists.
    around: Vec<(Vec<Block>, Vec<Option<u64>>)>,
    /// Open quotes too deep to be drawn as one.
    flat: usize,
    lists: Vec<Option<u64>>,
    marker: Option<Marker>,
    job: LayoutJob,
    heading: bool,
    bold: usize,
    italic: usize,
    struck: usize,
    /// Text that keeps its lines: a code block, or HTML shown as written.
    raw: Option<String>,
    table: Option<(Table, usize)>,
}

impl Page {
    /// `source` is what the event was read from.
    fn event(&mut self, event: Event<'_>, source: &str) {
        match event {
            Event::Start(tag) => self.start(tag, source),
            Event::End(tag) => self.end(tag, source),
            Event::Text(s) => match &mut self.raw {
                Some(raw) => raw.push_str(&s),
                None => self.text(&s),
            },
            Event::Html(s) => match &mut self.raw {
                Some(raw) => raw.push_str(&s),
                None => self.text(&s),
            },
            Event::InlineHtml(s) if matches!(s.as_ref(), "<br>" | "<br/>" | "<br />") => self.text("\n"),
            Event::InlineHtml(s) => self.text(&s),
            Event::Code(s) => {
                let format = TextFormat { background: c::row(), ..self.format(theme::mono(13.0)) };
                self.job.append(&s, 0.0, format);
            }
            Event::SoftBreak | Event::HardBreak => self.text("\n"),
            Event::Rule => {
                self.flush();
                self.push(Kind::Rule);
            }
            Event::TaskListMarker(done) => self.marker = Some(Marker::Task(done)),
            // Not asked for in `parse`.
            Event::InlineMath(_) | Event::DisplayMath(_) | Event::FootnoteReference(_) => {}
        }
    }

    fn start(&mut self, tag: Tag<'_>, source: &str) {
        match tag {
            Tag::Strong => self.bold += 1,
            Tag::Emphasis => self.italic += 1,
            // `12~13일, 14~15일` is no deletion: only `~~` strikes out.
            Tag::Strikethrough if source.starts_with("~~") => self.struck += 1,
            Tag::Strikethrough => self.text("~"),
            Tag::Heading { .. } => {
                self.flush();
                self.heading = true;
            }
            Tag::CodeBlock(_) | Tag::HtmlBlock => {
                self.flush();
                self.raw = Some(String::new());
            }
            Tag::BlockQuote(_) => {
                self.flush();
                if self.around.len() < QUOTES {
                    self.around.push((std::mem::take(&mut self.blocks), std::mem::take(&mut self.lists)));
                } else {
                    self.flat += 1;
                }
            }
            Tag::List(first) => {
                self.flush();
                self.lists.push(first);
            }
            Tag::Item => {
                self.flush();
                self.marker = Some(match self.lists.last_mut() {
                    Some(Some(n)) => {
                        let number = *n;
                        *n = n.saturating_add(1);
                        Marker::Number(number)
                    }
                    _ => Marker::Bullet,
                });
            }
            Tag::Table(align) => {
                self.flush();
                self.table = Some((Table { align, rows: Vec::new() }, 0));
            }
            Tag::TableHead | Tag::TableRow => {
                if let Some((table, _)) = &mut self.table {
                    table.rows.push(Vec::new());
                }
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd, source: &str) {
        match tag {
            TagEnd::Strong => self.bold = self.bold.saturating_sub(1),
            TagEnd::Emphasis => self.italic = self.italic.saturating_sub(1),
            TagEnd::Strikethrough if source.starts_with("~~") => self.struck = self.struck.saturating_sub(1),
            TagEnd::Strikethrough => self.text("~"),
            TagEnd::Paragraph | TagEnd::Item => self.flush(),
            TagEnd::Heading(_) => {
                self.flush();
                self.heading = false;
            }
            TagEnd::CodeBlock => {
                let code = self.raw.take().unwrap_or_default();
                self.push(Kind::Code(Arc::new(self.code(&code))));
            }
            TagEnd::HtmlBlock => {
                let html = self.raw.take().unwrap_or_default();
                self.text(html.trim_end());
                self.flush();
            }
            TagEnd::BlockQuote(_) => {
                self.flush();
                if self.flat > 0 {
                    self.flat -= 1;
                } else if let Some((blocks, lists)) = self.around.pop() {
                    let quoted = std::mem::replace(&mut self.blocks, blocks);
                    self.lists = lists;
                    self.push(Kind::Quote(quoted));
                }
            }
            TagEnd::List(_) => {
                self.flush();
                self.lists.pop();
            }
            TagEnd::TableCell => {
                let cell = std::mem::take(&mut self.job);
                if let Some((table, cells)) = &mut self.table {
                    *cells += 1;
                    if *cells <= CELLS
                        && let Some(row) = table.rows.last_mut()
                    {
                        row.push(cell);
                    }
                }
            }
            TagEnd::Table => {
                if let Some((table, cells)) = self.table.take() {
                    self.push(if cells <= CELLS {
                        Kind::Table(table)
                    } else {
                        Kind::Code(Arc::new(self.code(source)))
                    });
                }
            }
            _ => {}
        }
    }

    fn text(&mut self, s: &str) {
        let head = self.table.as_ref().is_some_and(|(table, _)| table.rows.len() == 1);
        let font = match (self.heading, self.bold > 0 || head) {
            (true, _) => theme::semibold(16.0),
            (false, true) => theme::semibold(14.0),
            (false, false) => theme::font(14.0),
        };
        self.job.append(s, 0.0, self.format(font));
    }

    fn format(&self, font_id: egui::FontId) -> TextFormat {
        let color = if self.around.is_empty() { c::text() } else { c::text_2() };
        let strikethrough = if self.struck > 0 { egui::Stroke::new(1.0, color) } else { egui::Stroke::NONE };
        TextFormat { font_id, color, italics: self.italic > 0, strikethrough, ..Default::default() }
    }

    fn code(&self, text: &str) -> LayoutJob {
        let mut job = LayoutJob::default();
        job.append(text.trim_end_matches('\n'), 0.0, self.format(theme::mono(13.0)));
        job
    }

    /// The open text ends here. An item without any keeps its marker.
    fn flush(&mut self) {
        if self.job.is_empty() && self.marker.is_none() {
            return;
        }
        let (job, marker) = (Arc::new(std::mem::take(&mut self.job)), self.marker.take());
        self.push(Kind::Text { job, heading: self.heading, marker });
    }

    fn push(&mut self, kind: Kind) {
        self.blocks.push(Block { depth: self.lists.len(), kind });
    }

    fn finish(mut self) -> Vec<Block> {
        self.flush();
        self.blocks
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The blocks in words, one line each.
    fn outline(blocks: &[Block]) -> Vec<String> {
        let mut out = Vec::new();
        for b in blocks {
            let line = match &b.kind {
                Kind::Text { job, marker: Some(marker), .. } => format!("{marker:?} {}", job.text),
                Kind::Text { job, heading, .. } => format!("{}{}", if *heading { "# " } else { "" }, job.text),
                Kind::Code(job) => format!("code {:?}", job.text),
                Kind::Table(t) => {
                    let row = |r: &Vec<LayoutJob>| r.iter().map(|j| j.text.as_str()).collect::<Vec<_>>().join(" ¦ ");
                    format!("table {}", t.rows.iter().map(row).collect::<Vec<_>>().join(" / "))
                }
                Kind::Quote(inner) => format!("quote [{}]", outline(inner).join("; ")),
                Kind::Rule => "rule".into(),
            };
            out.push(format!("{}{line}", "  ".repeat(b.depth)));
        }
        out
    }

    #[test]
    fn styles_text_without_requesting_embedded_resources() {
        let blocks =
            parse("## 제목\n\n7. **강조**\n8. [열기](https://example.org)\n\n`<tag>` ![이미지](file:///example)");
        assert_eq!(outline(&blocks), ["# 제목", "  Number(7) 강조", "  Number(8) 열기", "<tag> 이미지"]);
        let Kind::Text { job, .. } = &blocks[3].kind else { panic!("{blocks:?}") };
        assert_eq!(job.sections[0].format.font_id, theme::mono(13.0));
    }

    #[test]
    fn blocks_inside_lists_and_quotes_stay_where_they_belong() {
        let text = "- 하나\n\n  ```\n  a\n\n  b\n  ```\n  이어서\n  1. 안\n- [x] 둘\n-\n\n> 말\n> - 항목\n>\n> | a |\n> |---|\n> | b<br>c |\n\n---\n<b>\nx\n</b>";
        assert_eq!(
            outline(&parse(text)),
            [
                "  Bullet 하나",
                "  code \"a\\n\\nb\"",
                "  이어서",
                "    Number(1) 안",
                "  Task(true) 둘",
                "  Bullet ",
                "quote [말;   Bullet 항목; table a / b\nc]",
                "rule",
                "<b>\nx\n</b>",
            ]
        );
    }

    #[test]
    fn unfinished_and_oversized_answers_still_show_their_text() {
        // An answer cut in the middle of a table or of its code.
        assert_eq!(outline(&parse("| a | b |\n|---|---|\n| 1")), ["table a ¦ b / 1 ¦ "]);
        assert_eq!(outline(&parse("```sh\nls |")), ["code \"ls |\""]);
        assert_eq!(outline(&parse("| a | b |\n|--")), ["| a | b |\n|--"]);
        let row = format!("{}\n", "|x".repeat(50));
        let big = format!("{row}{}\n{}", "|-".repeat(50), row.repeat(60));
        let blocks = parse(&big);
        assert!(matches!(&blocks[..], [Block { kind: Kind::Code(job), .. }] if job.text == big.trim_end()));
        let deep = parse(&format!("{} 글", ">".repeat(200)));
        assert!(format!("{deep:?}").matches("Quote").count() <= QUOTES && format!("{deep:?}").contains('글'));
    }

    #[test]
    fn only_a_double_tilde_strikes_out() {
        let blocks = parse("12~13일, 14~15일 ~~아님~~");
        let Kind::Text { job, .. } = &blocks[0].kind else { panic!("{blocks:?}") };
        assert_eq!(job.text, "12~13일, 14~15일 아님");
        let struck: Vec<bool> = job.sections.iter().map(|s| s.format.strikethrough != egui::Stroke::NONE).collect();
        assert_eq!((struck.iter().filter(|s| **s).count(), struck.last()), (1, Some(&true)));
    }
}
