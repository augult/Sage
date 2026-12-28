//! Width-dependent command output. Store the fields rather than a rendered table:
//! the same history block can be displayed at a different width after a resize.
use super::{ACCENT, Paint, markdown, theme};
use unicode_width::UnicodeWidthStr;

pub(super) enum Listing {
    Session {
        id: String,
        current: bool,
        status: &'static str,
        turns: u32,
        model: String,
        title: String,
        closed: Option<String>,
    },
    Field {
        // Only Sage's own paint codes. Variable parts must be cleaned before painting.
        label: String,
        value: String,
        column: usize,
        dim: bool,
    },
}

/// Turn a record field into a single printable line; never interpret terminal
/// escapes from titles, paths or model identifiers as paint instructions.
pub(super) fn inline(s: &str) -> String {
    markdown::clean(s)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn ellipsis(s: &str, width: usize) -> String {
    if s.width() <= width {
        s.into()
    } else {
        format!("{}…", markdown::clip(s, width.saturating_sub(1)).trim_end())
    }
}

/// 'first' is the painted first-line prefix; 'at' is its width in terminal
/// cells. Every later line starts in the same column, including split long IDs.
fn hang(first: String, at: usize, body: &str, width: usize, dim: bool, p: &Paint) -> Vec<String> {
    let parts = markdown::literal(body, width.saturating_sub(at).max(1));
    if parts.is_empty() {
        return vec![first.trim_end().to_owned()];
    }
    let rest = " ".repeat(at);
    parts
        .into_iter()
        .enumerate()
        .map(|(i, part)| {
            let prefix = if i == 0 { &first } else { &rest };
            let part = if dim {
                theme::tint(p, theme::MUTED, &part)
            } else {
                part
            };
            format!("{prefix}{part}")
        })
        .collect()
}

impl Listing {
    pub fn rows(&self, columns: usize, p: &Paint) -> Vec<String> {
        // Keep one cell free so a host's automatic line wrap never decides the layout.
        let width = columns.saturating_sub(1).max(1);
        let margin = 2.min(width.saturating_sub(2));
        let left = " ".repeat(margin);
        let indent = 4.min(width.saturating_sub(2));
        let accent = |s: &str| p.wrap(&format!("38;5;{ACCENT}"), s);
        match self {
            Self::Field {
                label,
                value,
                column,
                dim,
            } => {
                if label.is_empty() {
                    return hang(left, margin, value, width, *dim, p);
                }
                let bare = markdown::clean(label);
                let label_end = margin + bare.width();
                let at = (*column).max(label_end + 1);
                if width.saturating_sub(at) >= 24 {
                    let prefix = format!("{left}{label}{}", " ".repeat(at - label_end));
                    return hang(prefix, at, value, width, *dim, p);
                }
                let mut out = if label_end <= width {
                    vec![format!("{left}{label}")]
                } else {
                    hang(left, margin, &bare, width, false, p)
                };
                out.extend(hang(" ".repeat(indent), indent, value, width, *dim, p));
                out
            }
            Self::Session {
                id,
                current,
                status,
                turns,
                model,
                title,
                closed,
            } => {
                let mark = if *current { accent("●") } else { " ".into() };
                let head = if width >= 8 {
                    format!("  {mark} ")
                } else {
                    String::new()
                };
                let mark_len = markdown::clean(&head).width();
                let ident = format!("{head}{}", accent(id));
                let id_end = mark_len + id.width();
                let turn_count = format!("{turns} {}", if *turns == 1 { "turn" } else { "turns" });
                // Keep fixed metadata columns across the table, but reserve a
                // readable title column before spending cells on the model.
                let at_id = id_end.max(mark_len + 20) + 2;
                let at_title = at_id + status.width().max(13) + 2 + turn_count.width().max(8) + 2;
                let mut body = title.clone();
                if let Some(why) = closed {
                    body.push_str(&format!(" [read-only: {why}]"));
                }
                if width.saturating_sub(at_title) >= 36 {
                    let mut prefix = format!(
                        "{ident}{}{status:<13}  {turn_count:>8}  ",
                        " ".repeat(at_id - id_end)
                    );
                    let mut at = at_title;
                    let model_room = width.saturating_sub(at + 42).min(24);
                    if model_room >= 12 {
                        let model = ellipsis(model, model_room);
                        prefix.push_str(&p.dim(&model));
                        prefix.push_str(&" ".repeat(model_room - model.width() + 2));
                        at += model_room + 2;
                    }
                    return hang(prefix, at, &body, width, false, p);
                }
                let indent = (mark_len + 2).min(width.saturating_sub(2));
                let meta = format!("{status} · {turn_count}");
                let mut out = if id_end + 2 + meta.width() <= width {
                    vec![format!("{ident}  {meta}")]
                } else {
                    let mut rows = if id_end <= width {
                        vec![ident]
                    } else {
                        // Only narrower than a single resume ID: keep its characters
                        // intact across adjacent physical lines without clipping it.
                        hang(String::new(), 0, id, width, false, p)
                    };
                    rows.extend(hang(" ".repeat(indent), indent, &meta, width, true, p));
                    rows
                };
                out.extend(hang(" ".repeat(indent), indent, &body, width, false, p));
                out
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const ID: &str = "20260401-093000-f1a2";
    const TITLE: &str = "Compare the two trail maps and identify the correct platform for the last evening train 東京 👩‍💻 cafe\u{301}";
    fn session() -> Listing {
        Listing::Session {
            id: ID.into(),
            current: true,
            status: "out of budget",
            turns: 1200,
            model: "fixture/long-model-id-東京-👩‍💻-edition".into(),
            title: TITLE.into(),
            closed: Some("older".into()),
        }
    }

    #[test]
    fn session_title_and_read_only_note_survive_reflow() {
        let session = session();
        for cols in [48, 80, 105, 120, 160] {
            for on in [true, false] {
                let rows = session.rows(cols, &Paint { on });
                let rows: Vec<_> = rows.iter().map(|r| markdown::clean(r)).collect();
                assert!(rows.iter().all(|r| r.width() < cols), "{rows:?}");
                assert!(rows[0].contains(ID), "{rows:?}");
                assert!(rows.join(" ").contains("out of budget"));
                assert!(rows.join(" ").contains("1200 turns"));
                let first = rows.iter().position(|r| r.contains("Compare")).unwrap();
                let pos = rows[first].find("Compare").unwrap();
                let indent = rows[first][..pos].width();
                assert!(indent > 0);
                assert!(
                    rows[first + 1..]
                        .iter()
                        .all(|r| r.starts_with(&" ".repeat(indent)))
                );
                let title = std::iter::once(&rows[first][pos..])
                    .chain(rows[first + 1..].iter().map(|r| r.trim_start()))
                    .collect::<Vec<_>>()
                    .join(" ");
                assert_eq!(title, format!("{TITLE} [read-only: older]"));
                assert_eq!(first == 0, cols >= 105);
            }
        }
    }

    #[test]
    fn field_continuations_keep_their_column_and_label_color() {
        let p = Paint { on: true };
        let model = "模型👨‍👩‍👧‍👦A".repeat(37);
        let field = Listing::Field {
            label: p.dim("model"),
            value: model.clone(),
            column: 15,
            dim: false,
        };
        for cols in [48, 80, 105, 120] {
            let rows = field.rows(cols, &p);
            assert!(rows[0].contains(&p.dim("model")));
            let plain: Vec<_> = rows.iter().map(|r| markdown::clean(r)).collect();
            assert!(plain.iter().all(|s| s.width() < cols));
            assert_eq!(plain.iter().map(|s| &s[15..]).collect::<String>(), model);
        }
    }

    #[test]
    fn long_labels_and_unbroken_values_never_force_native_wrap() {
        for cols in 16..=150 {
            let fields = [
                session(),
                Listing::Field {
                    label: "Label too wide for a single row in a narrow terminal".into(),
                    value: "長👩‍💻".repeat(24),
                    column: 33,
                    dim: true,
                },
            ];
            for f in &fields {
                let rows = f.rows(cols, &Paint { on: false });
                assert!(rows.iter().all(|r| r.width() < cols), "{cols}: {rows:?}");
            }
        }
    }

    #[test]
    fn normalized_fields_do_not_execute_ansi_or_split_emoji() {
        assert_eq!(
            inline("Weather\n\x1b[31m👩‍💻\x1b[0m\t東京"),
            "Weather 👩‍💻 東京"
        );
        assert_eq!(ellipsis("a👩‍💻b東京", 4), "a👩‍💻…");
    }
}
