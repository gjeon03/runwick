//! A selectable native paragraph. Parsing a message never resolves a URL or fetches an image.
use crate::theme::{self, c};
use egui::cache::{ComputerMut, FrameCache};
use egui::text::{LayoutJob, TextFormat};
use pulldown_cmark::{Event, Parser, Tag, TagEnd};
use std::sync::Arc;

pub(super) fn label(ui: &mut egui::Ui, text: &str) {
    let job = ui.ctx().memory_mut(|m| m.caches.cache::<FrameCache<Arc<LayoutJob>, Markdown>>().get(text).clone());
    ui.add(egui::Label::new(egui::WidgetText::LayoutJob(job)).selectable(true).wrap());
}

#[derive(Default)]
struct Markdown;

impl ComputerMut<&str, Arc<LayoutJob>> for Markdown {
    fn compute(&mut self, text: &str) -> Arc<LayoutJob> {
        let mut job = LayoutJob::default();
        let body = TextFormat { font_id: theme::font(14.0), color: c::TEXT, ..Default::default() };
        let code = TextFormat { font_id: theme::mono(13.0), background: c::PANEL_2, ..body.clone() };
        let mut heading = false;
        let mut bold = 0;
        let mut italic = 0;
        let mut in_code = false;
        let mut lists: Vec<Option<u64>> = Vec::new();
        let mut break_before = 0;
        for event in Parser::new(text) {
            let value = match event {
                Event::Start(Tag::Heading { .. }) => {
                    heading = true;
                    continue;
                }
                Event::Start(Tag::Strong) => {
                    bold += 1;
                    continue;
                }
                Event::End(TagEnd::Strong) => {
                    bold -= 1;
                    continue;
                }
                Event::Start(Tag::Emphasis) => {
                    italic += 1;
                    continue;
                }
                Event::End(TagEnd::Emphasis) => {
                    italic -= 1;
                    continue;
                }
                Event::Start(Tag::CodeBlock(_)) => {
                    in_code = true;
                    continue;
                }
                Event::End(TagEnd::Heading(_) | TagEnd::CodeBlock | TagEnd::Paragraph) => {
                    heading = false;
                    in_code = false;
                    break_before = if lists.is_empty() { 2 } else { 1 };
                    continue;
                }
                Event::Start(Tag::List(n)) => {
                    lists.push(n);
                    continue;
                }
                Event::End(TagEnd::List(_)) => {
                    lists.pop();
                    break_before = if lists.is_empty() { 2 } else { 1 };
                    continue;
                }
                Event::Start(Tag::Item) => {
                    break_before = break_before.max(1);
                    match lists.last_mut() {
                        Some(Some(n)) => {
                            let marker = format!("{n}. ");
                            *n = n.saturating_add(1);
                            marker.into()
                        }
                        _ => "• ".into(),
                    }
                }
                Event::Code(s) => {
                    line_break(&mut job, &body, &mut break_before);
                    job.append(&s, 0.0, code.clone());
                    continue;
                }
                Event::Text(s) | Event::Html(s) | Event::InlineHtml(s) => s,
                Event::SoftBreak | Event::HardBreak => "\n".into(),
                Event::Rule => {
                    break_before = 2;
                    continue;
                }
                _ => continue,
            };
            line_break(&mut job, &body, &mut break_before);
            let format = if in_code {
                code.clone()
            } else {
                let mut fmt = body.clone();
                if heading || bold > 0 {
                    fmt.font_id = theme::semibold(if heading { 16.0 } else { 14.0 });
                }
                fmt.italics = italic > 0;
                fmt
            };
            job.append(&value, 0.0, format);
        }
        Arc::new(job)
    }
}

fn line_break(job: &mut LayoutJob, format: &TextFormat, pending: &mut usize) {
    let count = std::mem::take(pending);
    if count > 0 && !job.text.is_empty() {
        let existing = job.text.bytes().rev().take_while(|b| *b == b'\n').take(count).count();
        job.append(&"\n\n"[..count - existing], 0.0, format.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn styles_text_without_requesting_embedded_resources() {
        let job = Markdown
            .compute("## 제목\n\n7. **강조**\n8. [열기](https://example.org)\n\n`<tag>` ![이미지](file:///example)");
        assert_eq!(job.text, "제목\n\n7. 강조\n8. 열기\n\n<tag> 이미지");
        assert!(job.sections.iter().any(|s| s.format.font_id == theme::mono(13.0)));
    }
}
