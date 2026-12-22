//! Typed UI for local commands, never inferred from transcript text.
use super::{ACCENT, Paint, activity::Action, markdown};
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

pub(super) struct Chip {
    title: String,
    pub result: Vec<ResultLine>,
    pub help: bool,
    pub expanded: bool,
    pub gap: bool,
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

impl Chip {
    pub fn new(title: &str, help: bool) -> Self {
        Self {
            title: safe(title),
            result: vec![],
            help,
            expanded: false,
            gap: false,
        }
    }

    pub fn layout(
        &self,
        columns: usize,
        paint: &Paint,
        buttons: &mut Vec<(usize, Action)>,
    ) -> Vec<String> {
        // Two-cell outer inset, blank cells at both chip edges, and a free
        // final column to avoid ConPTY performing its own wrap.
        let styled = paint.on && columns >= 12;
        let outer = if styled { 2 } else { 0 };
        let prompt = if columns >= 8 { 2 } else { 0 };
        let width = columns
            .saturating_sub(outer + if styled { 3 } else { 1 })
            .clamp(1, 84);
        let mut rows: Vec<(usize, String)> = vec![];
        let accent = |s: &str| paint.wrap(&format!("38;5;{ACCENT}"), s);
        let mut wrapped = |indent: usize, first: &str, text: &str, dim: bool| {
            let at = indent.min(width.saturating_sub(2));
            let parts = markdown::literal(text, width.saturating_sub(at));
            for (i, part) in parts.iter().enumerate() {
                let lead = if i == 0 { first } else { "" };
                let margin = at.saturating_sub(markdown::clean(lead).width());
                let content = if dim { paint.dim(part) } else { part.clone() };
                rows.push((
                    at + part.width(),
                    format!("{lead}{}{content}", " ".repeat(margin)),
                ));
            }
        };
        wrapped(
            prompt,
            &if prompt > 0 {
                accent("›")
            } else {
                String::new()
            },
            &if self.help && self.result.len() > 3 {
                format!(
                    "{}   [{}]",
                    self.title,
                    if self.expanded {
                        "Quick help ⌃"
                    } else {
                        "Full help ⌄"
                    }
                )
            } else {
                self.title.clone()
            },
            false,
        );
        if rows.is_empty() {
            rows.push((0, String::new()));
        }
        let add_result = |line: &ResultLine, rows: &mut Vec<(usize, String)>| {
            let text = safe(&line.text);
            let name = safe(&line.label);
            let col = prompt.min(width.saturating_sub(2));
            let lead = match line.kind {
                Kind::Error if col >= 2 => paint.red("×"),
                Kind::Success if col >= 2 => accent("✓"),
                _ => String::new(),
            };
            let indent = " ".repeat(col);
            if line.kind == Kind::Effort && col + 9 + text.width() <= width {
                let badge = paint.wrap("48;2;36;46;37;38;2;182;203;182", &format!(" {text} "));
                rows.push((
                    col + 9 + text.width(),
                    format!("{indent}{}{badge}", paint.dim("effort ")),
                ));
                return;
            }
            let text = if line.kind == Kind::Effort {
                format!("effort {text}")
            } else {
                text
            };
            if line.kind == Kind::Help && !name.is_empty() {
                let available = width.saturating_sub(col);
                let label_col = (name.width() + 2).max(23);
                if available.saturating_sub(label_col) >= 24 {
                    for (i, part) in markdown::literal(&text, available - label_col)
                        .into_iter()
                        .enumerate()
                    {
                        let head = if i == 0 {
                            format!("{}{}", accent(&name), " ".repeat(label_col - name.width()))
                        } else {
                            " ".repeat(label_col)
                        };
                        rows.push((
                            col + label_col + part.width(),
                            format!("{indent}{head}{}", paint.dim(&part)),
                        ));
                    }
                    return;
                }
                for part in markdown::literal(&name, available) {
                    rows.push((col + part.width(), format!("{indent}{}", accent(&part))));
                }
            }
            let aligned = if line.kind == Kind::Help {
                (col + 2).min(width.saturating_sub(2))
            } else {
                col
            };
            for (i, part) in markdown::literal(&text, width.saturating_sub(aligned))
                .into_iter()
                .enumerate()
            {
                let prefix = if i == 0 { lead.as_str() } else { "" };
                rows.push((
                    aligned + part.width(),
                    format!(
                        "{prefix}{}{}",
                        " ".repeat(aligned.saturating_sub(markdown::clean(prefix).width())),
                        paint.dim(&part)
                    ),
                ));
            }
        };
        if self.help && self.result.len() > 3 {
            // The title is the only disclosure target. Never turn its contents into a control.
            buttons.push((0, Action::CommandDetails));
        }
        let visible = if self.help && !self.expanded {
            self.result.len().min(3)
        } else {
            self.result.len()
        };
        for line in &self.result[..visible] {
            add_result(line, &mut rows);
        }
        let max = rows.iter().map(|(cols, _)| *cols).max().unwrap_or(0);
        rows.into_iter()
            .map(|(count, row)| {
                if styled {
                    let bg = "\x1b[48;5;235m";
                    let body = row.replace("\x1b[0m", &format!("\x1b[0m{bg}"));
                    format!(
                        "{}{bg} {body}{} \x1b[0m",
                        " ".repeat(outer),
                        " ".repeat(max.saturating_sub(count))
                    )
                } else {
                    row
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn chip_sanitizes_and_reflows_without_losing_text() {
        let s = safe("/cd \x1b[38;2;88;90;112m\x1b[0m\u{e133}\u{2066}café");
        assert_eq!(s, "/cd café");
        let mut chip = Chip::new("/cd", false);
        chip.result.push(ResultLine {
            label: String::new(),
            text: "folder ~/example-with-a-long-name/測試".into(),
            kind: Kind::Normal,
        });
        for cols in [12, 21, 33, 75] {
            let rows = chip.layout(cols, &Paint { on: true }, &mut vec![]);
            assert!(
                rows.iter().all(|row| markdown::clean(row).width() < cols),
                "{rows:?}"
            );
            let clean = rows
                .iter()
                .map(|r| markdown::clean(r).trim().to_owned())
                .collect::<String>()
                .replace(' ', "");
            assert!(
                clean.contains("folder~/example-with-a-long-name/測試"),
                "{clean}"
            );
        }
    }

    #[test]
    fn help_expands_without_masking_remaining_lines() {
        let mut chip = Chip::new("/help", true);
        for n in 0..10 {
            chip.result.push(ResultLine {
                label: format!("/item{n}"),
                text: format!("Description {n}"),
                kind: Kind::Help,
            });
        }
        let mut buttons = vec![];
        let rows = chip.layout(80, &Paint { on: true }, &mut buttons);
        assert!(rows.join("\n").contains("Full help"));
        assert!(!rows.join("\n").contains("Description 9"));
        assert_eq!(buttons.len(), 1);
        chip.expanded = true;
        let rows = chip.layout(80, &Paint { on: true }, &mut vec![]);
        assert!(rows.join("\n").contains("Description 9"));
        assert!(rows.join("\n").contains("Quick help"));
    }
}
