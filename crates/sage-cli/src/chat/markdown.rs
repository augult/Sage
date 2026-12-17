//! Render reply Markdown, leaving tool output, source text and the session log intact.
//! Wrap before painting so an ANSI sequence never changes the column count.
use nu_ansi_term::{Color, Style};
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::ACCENT;

pub(super) fn clean(text: &str) -> String {
    strip_ansi_escapes::strip_str(text.replace('\t', "    "))
}

pub(super) fn clip(text: &str, width: usize) -> &str {
    let mut used = 0;
    for (offset, g) in text.grapheme_indices(true) {
        used += g.width();
        if used > width {
            return &text[..offset];
        }
    }
    text
}

/// Byte ranges for one terminal row at a time. Never split a grapheme or discard
/// indentation in code. Keep punctuation with its word, even across a style change.
fn rows(mut text: &str, width: usize, code: bool) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        if text.is_empty() {
            return None;
        }
        let mut part = clip(text, width);
        if part.is_empty() {
            part = text.graphemes(true).next()?;
        }
        if !code
            && part.len() < text.len()
            && !text[part.len()..].starts_with(' ')
            && let Some((before, _)) = part.rsplit_once(' ')
            && !before.trim().is_empty()
        {
            part = before;
        }
        text = &text[part.len()..];
        if !code {
            text = text.trim_start_matches(' ');
            part = part.trim_end_matches(' ');
        }
        Some(part)
    })
}

/// Fixed-width rows for literal tool output and messages in the activity panel.
pub(super) fn literal(text: &str, width: usize) -> Vec<String> {
    clean(text)
        .lines()
        .flat_map(|line| {
            if line.is_empty() {
                vec![String::new()]
            } else {
                rows(line, width, false).map(str::to_owned).collect()
            }
        })
        .collect()
}

#[derive(Default)]
struct Line {
    text: String,
    // (starting byte, style). Inline markup can span several physical rows.
    starts: Vec<(usize, Style)>,
}

impl Line {
    fn push(&mut self, style: Style, text: &str) {
        if text.is_empty() {
            return;
        }
        if self.starts.last().is_none_or(|(_, s)| *s != style) {
            self.starts.push((self.text.len(), style));
        }
        // Character references in Markdown can decode into new controls.
        if text.chars().any(char::is_control) {
            self.text.push_str(&clean(text));
        } else {
            self.text.push_str(text);
        }
    }

    fn paint(&self, part: &str, color: bool) -> String {
        if !color || part.is_empty() {
            return part.to_owned();
        }
        let start = part.as_ptr() as usize - self.text.as_ptr() as usize;
        let end = start + part.len();
        let mut i = self.starts.partition_point(|(at, _)| *at <= start) - 1;
        let mut out = String::new();
        let mut pos = start;
        while pos < end {
            let until = self.starts.get(i + 1).map_or(end, |(at, _)| end.min(*at));
            out.push_str(&self.starts[i].1.paint(&self.text[pos..until]).to_string());
            pos = until;
            i += 1;
        }
        out
    }
}

#[derive(Default)]
struct List {
    number: Option<u64>,
    marker: String,
    pending: bool,
}

struct Body {
    width: usize,
    color: bool,
    lines: Vec<String>,
    line: Line,
    gap: bool,
    lists: Vec<List>,
    quotes: usize,
    code: bool,
}

impl Body {
    fn flush(&mut self) {
        if self.line.text.is_empty() {
            return;
        }
        if self.gap && !self.lines.is_empty() {
            self.lines.push(String::new());
        }
        self.gap = false;
        // Limit decoration in extremely deep lists or quotes on a narrow terminal.
        let mut prefix = "│ ".repeat(self.quotes.min(self.width / 6));
        for list in &mut self.lists {
            if list.pending {
                prefix.push_str(&list.marker);
                list.pending = false;
            } else {
                prefix.push_str(&" ".repeat(list.marker.width()));
            }
        }
        if self.code {
            prefix.push_str("│ ");
        }
        if prefix.width() > self.width.saturating_sub(4) {
            prefix.clear();
        }
        let continued = prefix
            .chars()
            .map(|c| if c == '│' { c } else { ' ' })
            .collect::<String>();
        let width = self.width.saturating_sub(prefix.width()).max(1);
        for (i, part) in rows(&self.line.text, width, self.code).enumerate() {
            let margin = if i == 0 { &prefix } else { &continued };
            let margin = if self.color && !margin.trim().is_empty() {
                Color::Fixed(ACCENT).paint(margin.as_str()).to_string()
            } else {
                margin.clone()
            };
            self.lines.push(margin + &self.line.paint(part, self.color));
        }
        self.line = Line::default();
    }

    fn block(&mut self) {
        self.flush();
        self.gap = !self.lines.is_empty();
    }

    fn text(&mut self, style: Style, text: &str) {
        for part in text.split_inclusive('\n') {
            if let Some(line) = part.strip_suffix('\n') {
                self.line.push(style, line);
                if self.line.text.is_empty() && self.code {
                    self.line.push(style, " ");
                }
                self.flush();
            } else {
                self.line.push(style, part);
            }
        }
    }
}

/// Each returned line starts and ends in the default terminal style. The caller
/// can indent it or scroll directly to any line in the middle of a paragraph.
pub(super) fn render(source: &str, width: usize, color: bool) -> Vec<String> {
    let source = clean(source);
    let mut b = Body {
        width: width.max(2),
        color,
        lines: vec![],
        line: Line::default(),
        gap: false,
        lists: vec![],
        quotes: 0,
        code: false,
    };
    let mut style = Style::new();
    let mut saved = Vec::new();
    let mut links = Vec::new();
    let mut table_cells = 0usize;
    let options =
        Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS | Options::ENABLE_TABLES;
    for event in Parser::new_ext(&source, options) {
        match event {
            Event::Start(tag) => {
                saved.push(style);
                match tag {
                    Tag::Heading { .. } => {
                        b.block();
                        style = style.bold().fg(Color::Fixed(ACCENT));
                    }
                    Tag::Strong => style = style.bold(),
                    Tag::Emphasis => style = style.italic(),
                    Tag::Strikethrough => style = style.strikethrough(),
                    Tag::CodeBlock(_) => {
                        b.block();
                        b.code = true;
                        style = style.fg(Color::Fixed(151));
                    }
                    Tag::List(number) => {
                        b.flush();
                        b.lists.push(List {
                            number,
                            ..List::default()
                        });
                    }
                    Tag::Item => {
                        b.flush();
                        if let Some(list) = b.lists.last_mut() {
                            list.marker = if let Some(n) = &mut list.number {
                                let marker = format!("{n}. ");
                                *n = n.saturating_add(1);
                                marker
                            } else {
                                "• ".into()
                            };
                            list.pending = true;
                        }
                    }
                    Tag::BlockQuote(_) => {
                        b.flush();
                        b.quotes += 1;
                    }
                    Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => {
                        links.push((b.line.text.len(), dest_url));
                        style = style.underline().fg(Color::Cyan);
                    }
                    Tag::Table(_) => b.block(),
                    Tag::TableHead => {
                        table_cells = 0;
                        style = style.bold();
                    }
                    Tag::TableRow => table_cells = 0,
                    Tag::TableCell => {
                        if table_cells > 0 {
                            b.line.push(Style::new().dimmed(), " │ ");
                        }
                        table_cells += 1;
                    }
                    _ => {}
                }
            }
            Event::End(tag) => {
                style = saved.pop().unwrap_or_default();
                match tag {
                    TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::Table | TagEnd::HtmlBlock => {
                        b.block()
                    }
                    TagEnd::CodeBlock => {
                        b.block();
                        b.code = false;
                    }
                    TagEnd::Item | TagEnd::TableHead | TagEnd::TableRow => b.flush(),
                    TagEnd::List(_) => {
                        b.flush();
                        b.lists.pop();
                        b.gap = b.lists.is_empty();
                    }
                    TagEnd::BlockQuote(_) => {
                        b.block();
                        b.quotes -= 1;
                    }
                    TagEnd::Link | TagEnd::Image => {
                        if let Some((start, url)) = links.pop()
                            && !url.is_empty()
                            && b.line.text.get(start..) != Some(url.as_ref())
                        {
                            b.line.push(style.dimmed(), &format!(" ({url})"));
                        }
                    }
                    _ => {}
                }
            }
            Event::Code(code) => b.line.push(style.fg(Color::Fixed(117)), &code),
            Event::Text(text) | Event::Html(text) | Event::InlineHtml(text) => b.text(style, &text),
            Event::SoftBreak | Event::HardBreak => b.flush(),
            Event::TaskListMarker(done) => b.line.push(style, if done { "[x] " } else { "[ ] " }),
            Event::Rule => {
                b.block();
                b.line.push(style.dimmed(), &"─".repeat(b.width.min(48)));
                b.block();
            }
            _ => {}
        }
    }
    b.flush();
    b.lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn styles_without_delimiters_and_hanging_indents() {
        let md = "## Report\n\n- **Project**: *Example Project* (from `README.md`)\n  - **Chapters:** one and two\n  - Next";
        let plain = render(md, 80, false).join("\n");
        assert_eq!(
            plain,
            "Report\n\n• Project: Example Project (from README.md)\n  • Chapters: one and two\n  • Next"
        );
        let styled = render(md, 80, true).join("\n");
        assert!(styled.contains("\x1b[1mProject"));
        assert!(styled.contains("\x1b[3mExample Project"));
        assert_eq!(clean(&styled), plain);
        assert_eq!(
            render("2. first item has many words\n3. second", 14, false),
            ["2. first item", "   has many", "   words", "3. second"]
        );
    }

    #[test]
    fn tables_keep_empty_leading_cells_aligned() {
        let rendered = render(
            "| Name | Value |\n| --- | --- |\n| | 42 |\n| first | |",
            80,
            false,
        );
        assert!(rendered.iter().any(|row| row == " │ 42"), "{rendered:?}");
        assert!(rendered.iter().any(|row| row == "first │"), "{rendered:?}");
    }

    #[test]
    fn code_and_literal_stars_are_never_stripped() {
        let md = "Use `a ** b` or `*.md`, 2 * 3 and \\*literal\\*.\n\n```python\nif ok:\n    x = a ** 2\n\nprint(x)\n```";
        assert_eq!(
            render(md, 80, false).join("\n"),
            "Use a ** b or *.md, 2 * 3 and *literal*.\n\n│ if ok:\n│     x = a ** 2\n│  \n│ print(x)"
        );
        assert_eq!(
            render("[site](https://example.org) <https://x.test>", 80, false),
            ["site (https://example.org) https://x.test"]
        );
    }

    #[test]
    fn safe_unicode_wrapping_and_long_replies() {
        let md = format!(
            "> **漢字** e\u{301} 👩‍💻\n\n{}\n\n{}",
            "x".repeat(90),
            "line\n".repeat(65)
        );
        let out = render(&md, 12, true);
        assert!(out.iter().all(|l| clean(l).width() <= 12));
        assert_eq!(out.iter().filter(|l| clean(l) == "line").count(), 65);
        assert_eq!(
            render("start\x1b[2J safe\x1b]0;title\x07!", 70, false),
            ["start safe!"]
        );
    }
}
