//! A local command in the chat: your line, shown like any message, and what it
//! printed in a soft box under it. Typed UI, never inferred from transcript text.
use super::{Paint, listing::Listing, markdown, sent_rows, theme};
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Normal,
    Success,
    Error,
    Help,
    Effort,
}

pub(super) struct ResultLine {
    pub label: String,
    pub text: String,
    pub kind: Kind,
}

/// One thing a command printed.
pub(super) enum Item {
    Result(ResultLine),
    Row(Listing),
    Text(String),
}

pub(super) struct Card {
    title: String,
    pub items: Vec<Item>,
}

fn safe(s: &str) -> String {
    markdown::clean(s)
        .chars()
        .filter(|&ch| {
            !ch.is_control()
                && !matches!(ch as u32, 0x061c | 0x200e..=0x200f | 0x202a..=0x202e | 0x2066..=0x2069
            | 0xe000..=0xf8ff | 0xf0000..=0xffffd | 0x100000..=0x10fffd)
        })
        .collect()
}

/// Rows written for the bare screen start two cells in; the box has its own padding.
fn outdent(row: String) -> String {
    row.strip_prefix("  ").map(str::to_owned).unwrap_or(row)
}

/// The fewest dots between a name in the help and what it does.
const LEADER: usize = 4;

/// The least room for what an entry of the help does.
const NOTE: usize = 24;
/// Where that starts in a narrow window: after the longest command name.
const NARROW: usize = 14;

/// One entry of the help where names with all they take leave no room beside
/// them. What a command takes goes last then, on a row of its own if it must.
fn narrow_help(name: &str, text: &str, room: usize, paint: &Paint, rows: &mut Vec<String>) {
    let (name, takes) = match name.split_once(' ') {
        Some((command, takes)) if command.starts_with('/') => (command, takes),
        _ => (name, ""),
    };
    let accent = |s: &str| theme::tint(paint, theme::SAGE, s);
    let blank = " ".repeat(NARROW);
    let mut lead = if name.width() + 2 <= NARROW {
        let dots = ".".repeat(NARROW - name.width());
        format!("{}{}", accent(name), theme::tint(paint, theme::DIM, &dots))
    } else {
        rows.push(accent(name));
        blank.clone()
    };
    let mut used = 0;
    for part in markdown::literal(text, room - NARROW) {
        used = part.width();
        rows.push(format!("{lead}{}", theme::tint(paint, theme::MUTED, &part)));
        lead.clone_from(&blank);
    }
    if takes.is_empty() {
        return;
    }
    if NARROW + used + 1 + takes.width() <= room
        && let Some(row) = rows.last_mut()
    {
        row.push_str(&format!(" {}", theme::tint(paint, theme::DIM, takes)));
        return;
    }
    for part in markdown::literal(takes, room - NARROW) {
        rows.push(format!("{blank}{}", theme::tint(paint, theme::DIM, &part)));
    }
}

/// `column` is where the descriptions of the help start.
fn result_rows(
    line: &ResultLine,
    room: usize,
    column: usize,
    paint: &Paint,
    rows: &mut Vec<String>,
) {
    let text = safe(&line.text);
    let name = safe(&line.label);
    let accent = |s: &str| theme::tint(paint, theme::SAGE, s);
    let muted = |s: &str| theme::tint(paint, theme::MUTED, s);
    let dots = |n: usize| theme::tint(paint, theme::DIM, &".".repeat(n));
    if line.kind == Kind::Effort {
        if 9 + text.width() <= room {
            let badge = paint.wrap("48;2;36;46;37;38;2;182;203;182", &format!(" {text} "));
            rows.push(format!("{}{badge}", muted("effort ")));
        } else {
            rows.extend(markdown::literal(&format!("effort {text}"), room));
        }
        return;
    }
    if line.kind == Kind::Help && !name.is_empty() {
        let roomy = room.saturating_sub(column) >= NOTE;
        if !roomy && room >= NARROW + NOTE - 4 {
            narrow_help(&name, &text, room, paint, rows);
            return;
        }
        if roomy {
            // A name too long for its column gets a line to itself.
            let alone = name.width() + LEADER > column;
            if alone {
                rows.push(accent(&name));
            }
            for (i, part) in markdown::literal(&text, room - column)
                .into_iter()
                .enumerate()
            {
                let head = if i == 0 && !alone {
                    format!("{}{}", accent(&name), dots(column - name.width()))
                } else {
                    " ".repeat(column)
                };
                rows.push(format!("{head}{}", muted(&part)));
            }
            return;
        }
        rows.extend(
            markdown::literal(&name, room)
                .iter()
                .map(|part| accent(part)),
        );
        let indent = 2.min(room.saturating_sub(1));
        rows.extend(
            markdown::literal(&text, room - indent)
                .iter()
                .map(|part| format!("{}{}", " ".repeat(indent), muted(part))),
        );
        return;
    }
    let mark = match line.kind {
        Kind::Success if room > 2 => format!("{} ", accent("✓")),
        Kind::Error if room > 2 => format!("{} ", theme::tint(paint, theme::RED, "×")),
        _ => String::new(),
    };
    let indent = if mark.is_empty() { 0 } else { 2 };
    for (i, part) in markdown::literal(&text, room - indent)
        .into_iter()
        .enumerate()
    {
        let head = if i == 0 {
            mark.clone()
        } else {
            " ".repeat(indent)
        };
        rows.push(format!("{head}{}", muted(&part)));
    }
}

impl Card {
    pub fn new(title: &str) -> Self {
        Self {
            title: safe(title),
            items: vec![],
        }
    }

    /// The output, no line wider than `room`.
    fn body(&self, room: usize, paint: &Paint) -> Vec<String> {
        // What a shell command printed keeps its own indentation.
        let shell = self.title.starts_with('!');
        // One column for every description of the help.
        let column = self
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Result(line) if line.kind == Kind::Help => {
                    Some(safe(&line.label).width() + LEADER)
                }
                _ => None,
            })
            .max()
            .unwrap_or_default()
            .min(34);
        let mut rows = vec![];
        for item in &self.items {
            match item {
                Item::Result(line) => result_rows(line, room, column, paint, &mut rows),
                // A listing keeps a free cell at the right and starts two in.
                Item::Row(row) => rows.extend(row.rows(room + 3, paint).into_iter().map(outdent)),
                Item::Text(text) => {
                    for line in text.split('\n') {
                        // A tab or a carriage return would push the border out of place.
                        let line = line
                            .replace('\t', "    ")
                            .chars()
                            .filter(|&c| c == '\x1b' || !c.is_control())
                            .collect();
                        let line = if shell { line } else { outdent(line) };
                        let line = line.trim_end().to_owned();
                        if markdown::clean(&line).width() <= room {
                            rows.push(line);
                        } else {
                            rows.extend(markdown::literal(&line, room));
                        }
                    }
                }
            }
        }
        // No blank rows against the border.
        let filled = |row: &String| !markdown::clean(row).trim().is_empty();
        let first = rows.iter().position(filled).unwrap_or(rows.len());
        let end = rows.iter().rposition(filled).map_or(first, |last| last + 1);
        rows.truncate(end);
        rows.split_off(first)
    }

    pub fn layout(&self, columns: usize, paint: &Paint) -> Vec<String> {
        let mut rows = sent_rows(&self.title, columns, paint);
        let indent = theme::indent(columns);
        let grid = theme::grid(columns);
        if grid < 18 {
            // No room for a box: the same lines under the message's text.
            let room = columns.saturating_sub(theme::margin(columns) + 3).max(1);
            let lead = " ".repeat(2.min(columns.saturating_sub(room + 1)));
            let body = self.body(room, paint);
            rows.extend(body.iter().map(|row| format!("{indent}{lead}{row}")));
            return rows;
        }
        let body = self.body(grid - 4, paint);
        if body.is_empty() {
            return rows;
        }
        // The box hugs its output: one cell of padding on every side.
        let widest = body
            .iter()
            .map(|row| markdown::clean(row).width())
            .max()
            .unwrap_or_default();
        let edge = |text: &str| theme::tint(paint, theme::LINE, text);
        let bar = "─".repeat(widest + 2);
        rows.push(String::new());
        rows.push(format!("{indent}{}", edge(&format!("╭{bar}╮"))));
        for row in body {
            let pad = " ".repeat(widest.saturating_sub(markdown::clean(&row).width()));
            rows.push(format!("{indent}{} {row}{pad} {}", edge("│"), edge("│")));
        }
        rows.push(format!("{indent}{}", edge(&format!("╰{bar}╯"))));
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(text: &str, kind: Kind) -> Item {
        Item::Result(ResultLine {
            label: String::new(),
            text: text.into(),
            kind,
        })
    }

    fn clean(rows: &[String]) -> Vec<String> {
        rows.iter().map(|row| markdown::clean(row)).collect()
    }

    #[test]
    fn a_card_sanitizes_and_reflows_without_losing_text() {
        let s = safe("/cd \x1b[38;2;88;90;112m\x1b[0m\u{e133}\u{2066}café");
        assert_eq!(s, "/cd café");
        let mut card = Card::new("/cd");
        card.items
            .push(said("folder ~/example-with-a-long-name/測試", Kind::Normal));
        for cols in [12, 21, 33, 75, 140] {
            let rows = clean(&card.layout(cols, &Paint { on: true }));
            assert!(rows.iter().all(|row| row.width() < cols), "{rows:?}");
            let text = rows
                .concat()
                .chars()
                .filter(|c| !matches!(c, ' ' | '│' | '─' | '╭' | '╮' | '╰' | '╯' | '▎'))
                .collect::<String>();
            assert!(
                text.contains("folder~/example-with-a-long-name/測試"),
                "{cols}: {text}"
            );
        }
    }

    #[test]
    fn the_command_is_a_message_and_its_output_sits_in_a_box() {
        let mut card = Card::new("/skills");
        let paint = Paint { on: true };
        // Nothing printed: the message alone.
        assert_eq!(clean(&card.layout(100, &paint)), ["   ▎ /skills"]);
        card.items.push(Item::Text(String::new()));
        card.items.push(Item::Row(Listing::Field {
            label: "● ui".into(),
            value: "Build or polish a UI".into(),
            column: 17,
            dim: true,
        }));
        card.items.push(Item::Text(String::new()));
        card.items.push(said("tests switches on", Kind::Success));
        card.items.push(Item::Text(String::new()));
        let rows = clean(&card.layout(100, &paint));
        assert_eq!(rows[0], "   ▎ /skills");
        assert_eq!(rows[1], "");
        assert!(rows[2].starts_with("   ╭─") && rows[2].ends_with('╮'));
        assert_eq!(rows[3], "   │ ● ui           Build or polish a UI │");
        assert!(rows[4].trim_start().trim_matches('│').trim().is_empty());
        assert!(rows[5].starts_with("   │ ✓ tests switches on "), "{rows:?}");
        assert!(rows[6].starts_with("   ╰─") && rows[6].ends_with('╯'));
        assert_eq!(rows.len(), 7);
        // One space beside the widest line, and no more.
        assert!(rows[2..].iter().all(|row| row.width() == rows[3].width()));
    }

    #[test]
    fn tabs_and_carriage_returns_leave_the_border_in_place() {
        let mut card = Card::new("!dir");
        card.items.push(Item::Text("a\tb\r\nc\r\n".into()));
        let rows = card.layout(100, &Paint { on: true });
        assert!(
            rows.iter().all(|row| !row.contains(['\t', '\r'])),
            "{rows:?}"
        );
        let rows = clean(&rows);
        assert_eq!(rows.len(), 6, "{rows:?}");
        assert!(rows[2..].iter().all(|row| row.width() == rows[2].width()));
    }

    #[test]
    fn shell_output_keeps_its_indentation() {
        let mut card = Card::new("!tree");
        card.items
            .push(Item::Text("top\n    deep\n  near   \n".into()));
        let rows = clean(&card.layout(100, &Paint { on: true }));
        assert_eq!(
            rows[2..],
            [
                "   ╭──────────╮",
                "   │ top      │",
                "   │     deep │",
                "   │   near   │",
                "   ╰──────────╯",
            ]
        );
    }

    #[test]
    fn help_shows_every_line() {
        let mut card = Card::new("/help");
        for n in 0..10 {
            card.items.push(Item::Result(ResultLine {
                label: format!("/item{n}"),
                text: format!("Description {n}"),
                kind: Kind::Help,
            }));
        }
        let rows = clean(&card.layout(80, &Paint { on: true })).join("\n");
        assert!((0..10).all(|n| rows.contains(&format!("Description {n}"))));
        assert!(!rows.contains("Full help"));
    }

    #[test]
    fn narrow_help_keeps_one_row_for_most_entries() {
        let mut card = Card::new("/help");
        for (name, text) in [
            ("/new", "start a new session"),
            ("/resume <id>", "reopen a session"),
            ("/effort [auto|low|high|max]", "set how hard it thinks"),
            ("Enter while working", "queue your message"),
        ] {
            card.items.push(Item::Result(ResultLine {
                label: name.into(),
                text: text.into(),
                kind: Kind::Help,
            }));
        }
        let rows = clean(&card.layout(48, &Paint { on: true }));
        let inside: Vec<_> = rows[3..rows.len() - 1]
            .iter()
            .map(|row| row.trim_matches([' ', '│']))
            .collect();
        assert_eq!(
            inside,
            [
                "/new..........start a new session",
                "/resume.......reopen a session <id>",
                "/effort.......set how hard it thinks",
                "[auto|low|high|max]",
                "Enter while working",
                "queue your message",
            ]
        );
    }

    #[test]
    fn help_descriptions_share_a_column_and_long_names_get_their_own_line() {
        let mut card = Card::new("/help");
        for name in [
            "/cd <dir>",
            "/effort [auto|low|high|max]",
            "/connect <provider|url>",
            "/a-name-far-too-long-to-share-a-line-with [anything]",
        ] {
            card.items.push(Item::Result(ResultLine {
                label: name.into(),
                text: "what it does".into(),
                kind: Kind::Help,
            }));
        }
        let rows = clean(&card.layout(100, &Paint { on: false }));
        let at: Vec<_> = rows
            .iter()
            .filter_map(|row| row.find("what it does").map(|i| row[..i].width()))
            .collect();
        assert_eq!(at.len(), 4, "{rows:?}");
        assert!(at.iter().all(|&column| column == at[0]), "{rows:?}");
        // Dots lead from a name to what it does.
        assert!(
            rows.iter()
                .any(|row| row.contains("/effort [auto|low|high|max].......what it does")),
            "{rows:?}"
        );
        assert!(
            rows.iter()
                .any(|row| row.contains("[anything]") && !row.contains("what"))
        );
    }
}
