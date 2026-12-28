//! One look for every keyboard hint: the key on a soft cap, what it does in quiet text. It takes
//! one row and never depends on a special font.
use super::{Paint, theme};
use unicode_width::UnicodeWidthStr;

fn cap(key: &str, color: bool) -> String {
    if color {
        format!("\x1b[48;5;237;38;5;253m {key} \x1b[0m")
    } else {
        format!("[{key}]")
    }
}
pub(super) fn fit(items: &[(&str, &str)], width: usize, color: bool) -> String {
    // Drop decoration, then labels, as a group. Never print half a keycap.
    let label_text = |label: &str| theme::tint(&Paint { on: color }, theme::MUTED, label);
    let budget = |v: &str| super::markdown::clean(v).width() <= width;
    for mode in 0..3 {
        let candidate = items
            .iter()
            .map(|(key, label)| match mode {
                0 => format!("{} {}", cap(key, color), label_text(label)),
                1 => format!("{key} {}", label_text(label)),
                _ => key.to_string(),
            })
            .collect::<Vec<_>>()
            .join("   ");
        if budget(&candidate) {
            return candidate;
        }
    }
    String::new()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn keycaps_never_split_even_on_narrow_terminals() {
        let keys = [("↑↓", "browse"), ("Enter", "select"), ("Esc", "dismiss")];
        for width in 1..96 {
            let text = super::super::markdown::clean(&fit(&keys, width, true));
            assert!(text.width() <= width);
            assert!(text.is_empty() || text.contains("Enter"));
        }
        assert!(fit(&keys, 90, false).contains("[Enter] select"));
    }
}
