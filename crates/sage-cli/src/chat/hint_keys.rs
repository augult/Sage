//! One terminal cell baseline for keyboard hints; never depend on a special font.
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Copy)]
pub(super) enum Key {
    CtrlEnd,
    F7,
    CtrlO,
    F5,
    F6,
    Browse,
    Enter,
    Esc,
}
impl Key {
    fn text(self) -> &'static str {
        match self {
            Self::CtrlEnd => "Ctrl+End",
            Self::F7 => "F7",
            Self::CtrlO => "Ctrl+O",
            Self::F5 => "F5",
            Self::F6 => "F6",
            Self::Browse => "↑↓",
            Self::Enter => "Enter",
            Self::Esc => "Esc",
        }
    }
}
fn cap(key: &str, color: bool) -> String {
    if color {
        format!("\x1b[48;5;237;38;5;253m {key} \x1b[0m")
    } else {
        format!("[{key}]")
    }
}
pub(super) fn marked(
    line: &str,
    keys: &[Key],
    columns: usize,
    color: bool,
    base: &str,
) -> Option<String> {
    if !color || keys.is_empty() || line.width() + 2 * keys.len() > columns {
        return None;
    }
    let mut rendered = format!("\x1b[{base}m");
    let mut rest = line;
    for key in keys {
        let w = key.text();
        let (head, tail) = rest.split_once(w)?;
        rendered.push_str(head);
        rendered.push_str(&cap(w, true));
        rendered.push_str(&format!("\x1b[{base}m"));
        rest = tail;
    }
    rendered.push_str(rest);
    rendered.push_str("\x1b[0m");
    Some(rendered)
}
pub(super) fn fit(items: &[(&str, &str)], width: usize, color: bool) -> String {
    // Drop decoration, then labels, as a group. Never print half a keycap.
    let budget = |v: &str| super::markdown::clean(v).width() <= width;
    for mode in 0..3 {
        let candidate = items
            .iter()
            .map(|(key, label)| match mode {
                0 => format!("{} {label}", cap(key, color)),
                1 => format!("{key} {label}"),
                _ => key.to_string(),
            })
            .collect::<Vec<_>>()
            .join("  ");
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
