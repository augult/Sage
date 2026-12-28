//! The rounded box of lists, dialogs and requests: a title in its top edge, and
//! where the list is scrolled to in its bottom one.
use super::theme::{self, Tone};
use super::{Paint, markdown};
use unicode_width::UnicodeWidthStr;

/// A row between the borders. A chosen one is filled from border to border.
pub(super) struct Row {
    pub text: String,
    pub chosen: bool,
}

impl Row {
    pub fn new(text: String) -> Self {
        Self {
            text,
            chosen: false,
        }
    }
}

/// Cells inside a box of the full width: outside it are the margins, the two
/// borders and the last column of the terminal, which stays free.
pub(super) fn room(columns: usize) -> usize {
    theme::grid(columns).saturating_sub(4)
}

/// Too narrow for a border around anything worth reading.
pub(super) fn fits(columns: usize) -> bool {
    theme::grid(columns) >= 18
}

/// `rows`, none wider than [`room`], in a box `inside` cells wide (its padding
/// not counted) or as wide as its widest row. Without space for a border, the
/// rows alone, `shift` cells in.
pub(super) fn boxed(
    title: &str,
    place: &str,
    rows: &[Row],
    inside: Option<usize>,
    edge: Tone,
    columns: usize,
    p: &Paint,
) -> Vec<String> {
    let indent = theme::indent(columns);
    if !fits(columns) {
        let room = columns.saturating_sub(theme::margin(columns) + 1).max(1);
        let named = (!title.is_empty()).then(|| theme::fit(title, room));
        return named
            .map(|title| format!("{indent}{}", theme::tint(p, edge, &title)))
            .into_iter()
            .chain(rows.iter().map(|row| format!("{indent}{}", row.text)))
            .collect();
    }
    let widest = rows
        .iter()
        .map(|row| markdown::clean(&row.text).width())
        .max()
        .unwrap_or_default();
    let title = theme::fit(title, room(columns).saturating_sub(4));
    let inside = inside
        .unwrap_or(widest)
        .max(widest)
        .max(title.width() + if title.is_empty() { 0 } else { 2 });
    let line = |text: &str| theme::tint(p, edge, text);
    let label = |text: &str| {
        if text.is_empty() {
            String::new()
        } else {
            format!(" {text} ")
        }
    };
    let title = label(&title);
    let mut out = vec![format!(
        "{indent}{}{}{}",
        line("╭─"),
        theme::tint(p, theme::MUTED, &title),
        line(&format!("{}╮", "─".repeat(inside + 1 - title.width())))
    )];
    for row in rows {
        let pad = " ".repeat(inside.saturating_sub(markdown::clean(&row.text).width()));
        let text = format!(" {}{pad} ", row.text);
        let text = if row.chosen && p.on {
            filled(&text, theme::SAGE_BACK)
        } else {
            text
        };
        out.push(format!("{indent}{}{text}{}", line("│"), line("│")));
    }
    let place = label(place);
    let place = if place.width() <= inside {
        place
    } else {
        String::new()
    };
    out.push(format!(
        "{indent}{}{}{}",
        line(&format!("╰{}", "─".repeat(inside + 1 - place.width()))),
        theme::tint(p, theme::DIM, &place),
        line("─╯")
    ));
    out
}

/// `text` on a background, which its own colours leave in place.
pub(super) fn filled(text: &str, back: Tone) -> String {
    let on = format!("\x1b[{}m", back.bg());
    format!(
        "{on}{}\x1b[0m",
        text.replace("\x1b[0m", &format!("\x1b[0m{on}"))
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_box_keeps_its_borders_in_line_at_every_width() {
        for on in [false, true] {
            let p = Paint { on };
            for columns in 1..130 {
                let text = theme::fit("Rename 日本語 to total_price", room(columns).max(1));
                let rows = [
                    Row {
                        text: theme::tint(&p, theme::SAGE, &text),
                        chosen: true,
                    },
                    Row::new(String::new()),
                ];
                let drawn = boxed("sessions", "1 of 11", &rows, None, theme::LINE, columns, &p);
                let widths: Vec<_> = drawn
                    .iter()
                    .map(|row| markdown::clean(row).width())
                    .collect();
                if fits(columns) {
                    assert!(
                        widths.iter().all(|w| *w == widths[0]),
                        "{columns}: {drawn:?}"
                    );
                    assert!(widths[0] < columns, "{columns}: {drawn:?}");
                }
            }
        }
    }
}
