//! Render reply Markdown, leaving tool output, source text and the session log intact.
//! Wrap before painting so an ANSI sequence never changes the column count.
use nu_ansi_term::{Color, Style};
use pulldown_cmark::{Alignment, CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::{ACCENT, Paint, code, theme};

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

/// Cells between two columns of a table: these many, or one less where that
/// saves a cell from wrapping.
const COLUMN_GAP: usize = 3;

/// The cells of a table, row by row; the first row is its heading.
#[derive(Default)]
struct Table {
    aligned: Vec<Alignment>,
    rows: Vec<Vec<Line>>,
}

impl Table {
    /// Columns side by side, each as wide as its widest cell. Where they do not
    /// fit, the widest ones give way and their cells wrap. Too narrow even for
    /// that, every row becomes a few lines of `heading: cell`.
    fn layout(&self, width: usize, p: &Paint) -> Vec<String> {
        /// Longer words may be cut: a column need not make room for them.
        const WORD: usize = 16;
        let count = self.rows.iter().map(Vec::len).max().unwrap_or(0);
        if count == 0 {
            return Vec::new();
        }
        let widest = |c: usize, of: &dyn Fn(&str) -> usize| {
            let cells = self.rows.iter().filter_map(|row| row.get(c));
            cells.map(|cell| of(&cell.text)).max().unwrap_or(0).max(1)
        };
        let mut widths: Vec<usize> = (0..count).map(|c| widest(c, &|t| t.width())).collect();
        let least: Vec<usize> = (0..count)
            .map(|c| {
                widest(c, &|t| {
                    t.split(' ').map(UnicodeWidthStr::width).max().unwrap_or(0)
                })
                .min(WORD)
            })
            .collect();
        let whole: usize = widths.iter().sum();
        let gap = if whole + COLUMN_GAP * (count - 1) <= width {
            COLUMN_GAP
        } else {
            COLUMN_GAP - 1
        };
        let free = width.saturating_sub(gap * (count - 1));
        while widths.iter().sum::<usize>() > free {
            let yielding = (0..count).filter(|&c| widths[c] > least[c]);
            let Some(at) = yielding.max_by_key(|&c| widths[c]) else {
                return self.stacked(width, p);
            };
            widths[at] -= 1;
        }
        let mut out = Vec::new();
        for (r, row) in self.rows.iter().enumerate() {
            let cells: Vec<Vec<&str>> = widths
                .iter()
                .enumerate()
                .map(|(c, &w)| {
                    row.get(c)
                        .map(|cell| rows(&cell.text, w, false).collect())
                        .unwrap_or_default()
                })
                .collect();
            let height = cells.iter().map(Vec::len).max().unwrap_or(0).max(1);
            for line in 0..height {
                let mut text = String::new();
                // Cells the row still owes before its next word: none are left
                // at its end.
                let mut owed = 0;
                for (c, &w) in widths.iter().enumerate() {
                    if c > 0 {
                        owed += gap;
                    }
                    let part = cells[c].get(line).copied().unwrap_or_default();
                    let spare = w - part.width().min(w);
                    let before = match self.aligned.get(c) {
                        Some(Alignment::Right) => spare,
                        Some(Alignment::Center) => spare / 2,
                        _ => 0,
                    };
                    if !part.is_empty() {
                        text.push_str(&" ".repeat(owed + before));
                        text.push_str(&row[c].paint(part, p.on));
                        owed = 0;
                    } else {
                        owed += before;
                    }
                    owed += spare - before;
                }
                out.push(text);
            }
            if r == 0 {
                let rule = widths.iter().sum::<usize>() + gap * (count - 1);
                out.push(theme::tint(p, theme::LINE, &"─".repeat(rule)));
            }
        }
        out
    }

    fn stacked(&self, width: usize, p: &Paint) -> Vec<String> {
        let mut out = Vec::new();
        let Some((heading, body)) = self.rows.split_first() else {
            return out;
        };
        for row in body {
            if !out.is_empty() {
                out.push(String::new());
            }
            let filled = row
                .iter()
                .enumerate()
                .filter(|(_, cell)| !cell.text.is_empty());
            for (c, cell) in filled {
                let mut line = Line::default();
                if let Some(name) = heading.get(c).filter(|name| !name.text.is_empty()) {
                    line.push(Style::new().bold(), &format!("{}: ", name.text));
                }
                for (i, (at, style)) in cell.starts.iter().enumerate() {
                    let end = cell
                        .starts
                        .get(i + 1)
                        .map_or(cell.text.len(), |(at, _)| *at);
                    line.push(*style, &cell.text[*at..end]);
                }
                out.extend(rows(&line.text, width, false).map(|part| line.paint(part, p.on)));
            }
        }
        out
    }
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
    /// What stands left of the text in lists and quotes: on its first row, and
    /// on the ones after it.
    fn prefix(&mut self) -> (String, String) {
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
        (prefix, continued)
    }

    fn margin(&self, text: &str) -> String {
        if self.color && !text.trim().is_empty() {
            Color::Fixed(ACCENT).paint(text).to_string()
        } else {
            text.to_owned()
        }
    }

    /// Rows that are laid out already, at the place of a paragraph.
    fn place(&mut self, make: impl FnOnce(usize, &Paint) -> Vec<String>) {
        self.block();
        if self.gap {
            self.lines.push(String::new());
        }
        self.gap = false;
        let (prefix, continued) = self.prefix();
        let width = self.width.saturating_sub(prefix.width()).max(1);
        let made = make(width, &Paint { on: self.color });
        for (i, row) in made.into_iter().enumerate() {
            let margin = self.margin(if i == 0 { &prefix } else { &continued });
            self.lines.push(margin + &row);
        }
        self.gap = true;
    }

    fn flush(&mut self) {
        if self.line.text.is_empty() {
            return;
        }
        if self.gap && !self.lines.is_empty() {
            self.lines.push(String::new());
        }
        self.gap = false;
        let (prefix, continued) = self.prefix();
        let width = self.width.saturating_sub(prefix.width()).max(1);
        for (i, part) in rows(&self.line.text, width, self.code).enumerate() {
            let margin = self.margin(if i == 0 { &prefix } else { &continued });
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
    let mut table = None::<Table>;
    // The language and the text of a block of code with a ground of its own.
    let mut code_block = None::<(String, String)>;
    let options =
        Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS | Options::ENABLE_TABLES;
    for event in Parser::new_ext(&source, options) {
        match event {
            Event::Start(tag) => {
                saved.push(style);
                let heading = matches!(tag, Tag::TableHead);
                match tag {
                    Tag::Heading { .. } => {
                        b.block();
                        style = style.bold().fg(Color::Fixed(ACCENT));
                    }
                    Tag::Strong => style = style.bold(),
                    Tag::Emphasis => style = style.italic(),
                    Tag::Strikethrough => style = style.strikethrough(),
                    Tag::CodeBlock(kind) if color => {
                        let language = match kind {
                            CodeBlockKind::Fenced(language) => language.to_string(),
                            CodeBlockKind::Indented => String::new(),
                        };
                        code_block = Some((language, String::new()));
                    }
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
                    Tag::Table(aligned) => {
                        b.block();
                        table = Some(Table {
                            aligned,
                            rows: Vec::new(),
                        });
                    }
                    Tag::TableHead | Tag::TableRow => {
                        if heading {
                            style = style.bold();
                        }
                        if let Some(table) = &mut table {
                            table.rows.push(Vec::new());
                        }
                    }
                    _ => {}
                }
            }
            Event::End(tag) => {
                style = saved.pop().unwrap_or_default();
                match tag {
                    TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::HtmlBlock => b.block(),
                    TagEnd::TableCell => {
                        let cell = std::mem::take(&mut b.line);
                        if let Some(row) = table.as_mut().and_then(|t| t.rows.last_mut()) {
                            row.push(cell);
                        }
                    }
                    TagEnd::Table => {
                        if let Some(table) = table.take() {
                            b.place(|width, p| table.layout(width, p));
                        }
                    }
                    TagEnd::CodeBlock if code_block.is_some() => {
                        if let Some((language, text)) = code_block.take()
                            && !text.trim().is_empty()
                        {
                            b.place(|width, p| code::block(&clean(&text), &language, width, p));
                        }
                    }
                    TagEnd::CodeBlock => {
                        b.block();
                        b.code = false;
                    }
                    TagEnd::Item => b.flush(),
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
            Event::Text(text) if let Some((_, block)) = &mut code_block => block.push_str(&text),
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
    fn table_cells_stand_under_their_headings() {
        let md = "| Name | Value | Notes |\n| --- | --: | --- |\n| | 42 | |\n| `first` | 7 | a **bold** 日本 word |";
        assert_eq!(
            render(md, 80, false),
            [
                "Name    Value   Notes",
                "────────────────────────────────",
                "           42",
                "first       7   a bold 日本 word",
            ]
        );
        // Too wide: the widest column gives way and its cells wrap.
        assert_eq!(
            render(md, 27, false),
            [
                "Name   Value  Notes",
                "───────────────────────────",
                "          42",
                "first      7  a bold 日本",
                "              word",
            ]
        );
        assert_eq!(
            render(md, 14, false),
            [
                "Value: 42",
                "",
                "Name: first",
                "Value: 7",
                "Notes: a bold",
                "日本 word"
            ]
        );
        for width in 2..90 {
            let rows = render(md, width, true);
            assert!(
                rows.iter().all(|row| clean(row).width() <= width),
                "{width}: {rows:?}"
            );
        }
    }

    #[test]
    fn code_stands_on_its_own_ground_without_a_bar_to_copy() {
        let rows = render("Run:\n\n```sh\nls -l\n```\n\nThen:\n\n> quoted", 40, true);
        let clean: Vec<_> = rows.iter().map(|row| clean(row)).collect();
        assert_eq!(clean[2].trim(), "sh");
        assert_eq!(clean[3].trim_end(), "  ls -l");
        assert!(clean[2..5].iter().all(|row| row.width() == 40), "{clean:?}");
        assert_eq!(clean[5..], ["", "Then:", "", "│ quoted"]);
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
