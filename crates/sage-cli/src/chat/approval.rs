//! A request to run something: all of what would run, before you decide. Only the harness can
//! act on the answer.
use super::frame::{self, Row};
use super::{Paint, hint_keys, markdown, theme};
use sage_core::{
    events::{Event, EventKind},
    provider::ToolCall,
    repair,
};
use unicode_width::UnicodeWidthStr;

/// Use the same normalized arguments the executor uses, not the ellipsized event summary.
/// Match the index as well as the id: providers sometimes reuse call ids in a batch.
pub(super) fn operation(before: &[Event], turn: u32, tool: &str, summary: &str) -> String {
    let args = (|| {
        let start = before.iter().rev().find_map(|e| match &e.kind {
            EventKind::StepStart {
                turn: t,
                idx,
                call_id,
                tool: name,
                ..
            } if *t == turn => Some((*idx, call_id, name)),
            _ => None,
        })?;
        if start.2 != tool {
            return None;
        }
        let call = before
            .iter()
            .rev()
            .find_map(|e| match &e.kind {
                EventKind::Model { turn: t, calls, .. } if *t == turn => Some(calls),
                _ => None,
            })?
            .get(start.0 as usize)?;
        if call.id != *start.1 {
            return None;
        }
        let raw = ToolCall {
            id: call.id.clone(),
            name: call.name.clone(),
            arguments: call.arguments.clone(),
        };
        let parsed = repair::parse_calls(&[raw]).0.pop()?;
        (parsed.error.is_none() && parsed.tool?.name() == tool).then_some(parsed.args)
    })();
    let Some(map) = args.as_ref().and_then(|v| v.as_object()) else {
        return format!("Recorded summary only: {}", safe_text(summary));
    };
    let mut fields = Vec::new();
    for (k, v) in map {
        let value = match v.as_str() {
            Some(s) => safe_text(s),
            None => safe_text(&v.to_string()),
        };
        fields.push(format!("{}: {value}", safe_text(k)));
    }
    fields.join("\n")
}

/// Do not replay control sequences from commands as terminal instructions.
fn safe_text(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if (c.is_control() && c != '\n')
            || matches!(c, '\u{061c}'|'\u{200e}'|'\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
        {
            out.extend(c.escape_default());
        } else {
            out.push(c);
        }
    }
    out
}

/// Rows of the request in view before it is opened, and while it is.
const PREVIEW: usize = 6;
const PAGE: usize = 12;

pub(super) struct Approval {
    pub id: u64,
    pub open: bool,
    pub page: usize,
    title: String,
    /// What there is to say beyond "this may change your files".
    warning: Option<String>,
    operation: String,
    cache: Option<(usize, Vec<String>)>,
}

impl Approval {
    pub fn new(id: u64, tool: &str, summary: &str, reason: &str, operation: String) -> Self {
        let subject = summary.lines().next().unwrap_or("").trim();
        let title = match tool {
            "shell" => "run this command?".to_owned(),
            "write" => format!("write {subject}?"),
            "edit" => format!("edit {}?", subject.split(" @").next().unwrap_or(subject)),
            "watch" => "run this check now and after every change?".to_owned(),
            _ => format!("allow {tool} {subject}?"),
        };
        let warning = match reason {
            "this step changes the workspace"
            | "this step runs a command, and again after every change" => None,
            other => Some(safe_text(other)),
        };
        // The title names the file, and a command needs no label.
        let mut lines: Vec<&str> = operation.split('\n').collect();
        if matches!(tool, "write" | "edit") && lines.len() > 1 {
            lines.retain(|line| !line.starts_with("path: "));
        }
        let mut operation = lines.join("\n");
        if matches!(tool, "shell" | "watch")
            && let Some(at) = lines.iter().position(|line| line.starts_with("cmd: "))
        {
            // First what runs, then how.
            let before = lines[..at].join("\n");
            let command = lines[at..].join("\n");
            operation = command["cmd: ".len()..].to_owned();
            if !before.is_empty() {
                operation = format!("{operation}\n{before}");
            }
        }
        Self {
            id,
            open: false,
            page: 0,
            title: safe_text(&title).replace('\n', " "),
            warning,
            operation,
            cache: None,
        }
    }

    /// The request in a box, in at most `available` rows where that is possible.
    pub fn render(&mut self, columns: usize, available: usize, p: &Paint) -> Vec<String> {
        let inner = if frame::fits(columns) {
            frame::room(columns)
        } else {
            columns.saturating_sub(theme::margin(columns) + 1)
        }
        .max(1);
        // Never clip a safety warning to make room for the request itself.
        let warning: Vec<Row> = self
            .warning
            .iter()
            .flat_map(|text| markdown::literal(text, inner))
            .map(|row| Row::new(theme::strong(p, theme::AMBER, &row)))
            .collect();
        let cache = self.cache.get_or_insert_with(|| (0, vec![]));
        if cache.0 != inner {
            let mut rows = Vec::new();
            for line in self.operation.trim_end_matches('\n').split('\n') {
                // Broken after a space where there is one.
                let parts = super::code::wrap(line, inner, 0);
                let last = parts.len() - 1;
                rows.extend(parts.into_iter().enumerate().map(|(i, (_, part))| {
                    let part = &line[part];
                    // The space a row breaks after needs no cell of the box.
                    let shown = if i < last { part.trim_end() } else { part };
                    shown.to_owned()
                }));
            }
            *cache = (inner, rows);
        }
        let all = &cache.1;
        // The borders, the keys and the line that says there is more.
        let free = available
            .saturating_sub(warning.len() + 4)
            .clamp(1, if self.open { PAGE } else { PREVIEW });
        let pages = all.len().div_ceil(free).max(1);
        let whole = all.len() <= free;
        if whole {
            self.open = false;
        }
        self.page = if self.open {
            self.page.min(pages - 1)
        } else {
            0
        };
        let mut rows = warning;
        rows.extend(
            all.iter()
                .skip(self.page * free)
                .take(free)
                .map(|row| Row::new(theme::tint(p, theme::BODY, row))),
        );
        if !whole {
            let left = all.len().saturating_sub((self.page + 1) * free);
            let more = if self.open {
                format!("page {} of {pages} · PgUp/PgDn", self.page + 1)
            } else {
                format!("{left} more lines")
            };
            rows.push(Row::new(theme::tint(
                p,
                theme::AMBER,
                &theme::fit(&more, inner),
            )));
        }
        let mut lines = frame::boxed(&self.title, "", &rows, None, theme::AMBER, columns, p);
        let mut keys = vec![("F5", "allow"), ("F6", "deny")];
        if !whole {
            keys.push(("Ctrl+O", if self.open { "close" } else { "show all" }));
        }
        let indent = theme::indent(columns);
        let room = columns.saturating_sub(indent.len() + 3).max(1);
        lines.push(format!("{indent}  {}", hint_keys::fit(&keys, room, p.on)));
        lines
    }
}

// Fixed columns, not word wrapping: spaces and indentation in the command are data.
pub(super) fn fixed_rows(text: &str, width: usize) -> Vec<String> {
    use unicode_segmentation::UnicodeSegmentation;
    let mut rows = vec![];
    for line in text.split('\n') {
        let mut row = String::new();
        let mut used = 0;
        for g in line.graphemes(true) {
            let w = g.width();
            if used + w > width && !row.is_empty() {
                rows.push(std::mem::take(&mut row));
                used = 0;
            }
            row.push_str(g);
            used += w;
        }
        rows.push(row);
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_whole_command_is_in_view_before_anything_is_allowed() {
        let p = Paint { on: false };
        let command = "rm -rf build dist && python3 scripts/release.py --dry-run";
        let mut a = Approval::new(
            1,
            "shell",
            command,
            "this step changes the workspace",
            format!("cwd: sub\ncmd: {command}\nexpect: {{}}"),
        );
        let rows = a.render(88, 20, &p);
        let text = rows.join("\n");
        assert!(
            text.contains("run this command?") && text.contains(command),
            "{text}"
        );
        assert!(
            text.contains("cwd: sub") && text.contains("[F5] allow"),
            "{text}"
        );
        assert!(
            !text.contains("Ctrl+O"),
            "there is nothing more to show: {text}"
        );
        // Narrow and short, it says how much is out of view.
        let long = (0..40)
            .map(|n| format!("echo {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        let reason = "Warning with several words that cannot fit on one narrow line.";
        let mut a = Approval::new(1, "shell", "echo 0", reason, format!("cmd: {long}"));
        for columns in [8, 20, 32, 60, 120] {
            for available in [1, 8, 12, 30] {
                for open in [false, true] {
                    (a.open, a.page) = (open, 99);
                    let rows = a.render(columns, available, &p);
                    assert!(
                        rows.iter().all(|row| row.width() < columns),
                        "{columns}: {rows:?}"
                    );
                    let words = rows
                        .iter()
                        .map(|row| row.trim_matches([' ', '│']))
                        .collect::<Vec<_>>()
                        .join(" ");
                    if columns >= 32 {
                        assert!(words.contains(reason), "{words}");
                        assert!(words.contains("F5") && words.contains("F6"), "{words}");
                        assert!(words.contains(if open { "page " } else { "more lines" }));
                        assert_eq!(words.contains("echo 39"), open, "{words}");
                    }
                }
            }
        }
        let mut a = Approval::new(
            1,
            "write",
            "NOTES.md",
            "this step changes the workspace",
            "path: NOTES.md\ncontent: # Notes".into(),
        );
        let text = a.render(88, 20, &p).join("\n");
        assert!(
            text.contains(" write NOTES.md? ") && !text.contains("path: "),
            "{text}"
        );
        assert!(text.contains("content: # Notes"), "{text}");
    }

    #[test]
    fn literal_controls_and_column_wrap_preserve_the_inspected_command() {
        let text = safe_text("echo  漢字\n  a\tb\r\u{1b}x\u{202e}");
        assert!(!text.contains(['\r', '\t', '\u{1b}', '\u{202e}']));
        assert!(text.contains("\\t") && text.contains("\\r") && text.contains("\\u{202e}"));
        assert_eq!(
            fixed_rows(" ab  cd\n  漢字", 4),
            [" ab ", " cd", "  漢", "字"]
        );
    }
}
