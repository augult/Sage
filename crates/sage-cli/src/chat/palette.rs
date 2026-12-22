//! Own the cells we draw, but let Reedline accept completions and edit spans.
use super::{ACCENT, MENU_ROWS, hint_keys, listing, markdown};
use reedline::{Completer, Editor, IdeMenu, Menu, MenuEvent, MenuSettings, Painter, Suggestion};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use unicode_width::UnicodeWidthStr;

pub(super) struct Palette {
    inner: IdeMenu,
    selected: usize,
    columns: usize,
    command_strip: Arc<AtomicBool>,
}
impl Palette {
    pub fn new(inner: IdeMenu, command_strip: Arc<AtomicBool>) -> Self {
        Self {
            inner,
            selected: 0,
            columns: 80,
            command_strip,
        }
    }
    fn visible(&self, n: usize) -> (usize, usize) {
        let n = n.min(usize::from(MENU_ROWS)).min(self.get_values().len());
        if n == 0 {
            return (0, 0);
        }
        (self.selected.saturating_add(1).saturating_sub(n), n)
    }
}
fn label_width(vals: &[Suggestion], stacked: bool, width: usize) -> usize {
    vals.iter()
        .map(|v| super::listing::inline(&v.value).width())
        .max()
        .unwrap_or(1)
        .min(if stacked {
            width.saturating_sub(4)
        } else {
            width.saturating_sub(6) / 2
        })
        .max(1)
}
impl Menu for Palette {
    fn settings(&self) -> &MenuSettings {
        self.inner.settings()
    }
    fn is_active(&self) -> bool {
        self.inner.is_active()
    }
    fn set_active(&mut self, a: bool) {
        self.inner.set_active(a);
        if !a {
            self.command_strip.store(false, Ordering::Relaxed);
        }
    }
    fn clear_input(&mut self) {
        self.inner.clear_input();
    }
    fn menu_event(&mut self, event: MenuEvent) {
        let n = self.inner.get_values().len().max(1);
        self.selected = match &event {
            MenuEvent::NextElement | MenuEvent::MoveDown | MenuEvent::MoveRight => {
                (self.selected + 1) % n
            }
            MenuEvent::PreviousElement | MenuEvent::MoveUp | MenuEvent::MoveLeft => {
                (self.selected + n - 1) % n
            }
            MenuEvent::NextPage => (self.selected + usize::from(MENU_ROWS)).min(n - 1),
            MenuEvent::PreviousPage => self.selected.saturating_sub(usize::from(MENU_ROWS)),
            _ => 0,
        };
        if matches!(event, MenuEvent::Deactivate) {
            self.command_strip.store(false, Ordering::Relaxed);
        }
        self.inner.menu_event(event);
    }
    fn can_quick_complete(&self) -> bool {
        self.inner.can_quick_complete()
    }
    fn can_partially_complete(&mut self, u: bool, e: &mut Editor, c: &mut dyn Completer) -> bool {
        self.inner.can_partially_complete(u, e, c)
    }
    fn update_values(&mut self, e: &mut Editor, c: &mut dyn Completer) {
        self.inner.update_values(e, c);
    }
    fn reset_position(&mut self) {
        self.selected = 0;
        self.inner.reset_position();
    }
    fn update_working_details(&mut self, e: &mut Editor, c: &mut dyn Completer, p: &Painter) {
        self.inner.update_working_details(e, c, p);
        self.columns = usize::from(p.screen_width());
        self.selected = self
            .selected
            .min(self.inner.get_values().len().saturating_sub(1));
        self.inner.set_selection(self.selected);
        self.command_strip.store(
            is_command_draft(e.get_buffer()) && !self.inner.get_values().is_empty(),
            Ordering::Relaxed,
        );
    }
    fn replace_in_buffer(&self, e: &mut Editor) {
        self.inner.replace_in_buffer(e);
    }
    fn menu_required_lines(&self, columns: u16) -> u16 {
        if self.command_strip.load(Ordering::Relaxed) {
            return STRIP_ROWS;
        }
        let n = self.get_values().len().min(usize::from(MENU_ROWS));
        (n + usize::from(n > 0 && columns < 58)) as u16
    }
    fn get_values(&self) -> &[Suggestion] {
        self.inner.get_values()
    }
    fn set_selection(&mut self, i: usize) {
        if i < self.get_values().len() {
            self.selected = i;
            self.inner.set_selection(i);
        }
    }
    fn min_rows(&self) -> u16 {
        self.menu_required_lines(self.columns as u16)
    }
    fn results_are_provisional(&self) -> bool {
        self.inner.results_are_provisional()
    }
    fn is_awaiting_first_answer(&self) -> bool {
        self.inner.is_awaiting_first_answer()
    }
    fn set_cursor_pos(&mut self, p: (u16, u16)) {
        self.inner.set_cursor_pos(p);
    }
    fn menu_string(&self, lines: u16, ansi: bool) -> String {
        if self.command_strip.load(Ordering::Relaxed) {
            return strip_text(self.get_values(), self.selected, self.columns, lines, ansi);
        }
        let room = usize::from(lines);
        let width = self.columns.saturating_sub(1);
        let stacked = self.columns < 58 && room >= 2;
        let (start, n) = self.visible(room.saturating_sub(usize::from(stacked)));
        let vals = &self.get_values()[start..start + n];
        let title_width = label_width(vals, stacked, width);
        let mut rows = vec![];
        for (r, value) in vals.iter().enumerate() {
            let sel = r + start == self.selected;
            let name = super::listing::inline(&value.value);
            let name = markdown::clip(&name, title_width);
            let text = format!(
                " {} {name}{}",
                if sel { "›" } else { " " },
                " ".repeat(title_width.saturating_sub(name.width()))
            );
            let text = markdown::clip(&text, width);
            let mut row = if ansi {
                format!(
                    "\x1b[{}38;5;{ACCENT}m{text}\x1b[0m",
                    if sel { "48;5;236;1;" } else { "" }
                )
            } else {
                text.to_string()
            };
            if sel && let Some(note) = value.description.as_deref() {
                let note = super::listing::inline(note);
                let col = if stacked { 3 } else { text.width() + 3 };
                if col < width {
                    let note = markdown::clip(&note, width - col);
                    let note = if ansi {
                        format!("\x1b[38;5;249m{note}\x1b[0m")
                    } else {
                        note.to_string()
                    };
                    if stacked {
                        rows.push(row);
                        row = format!("   {note}");
                    } else {
                        row.push_str("   ");
                        row.push_str(&note);
                    }
                }
            }
            rows.push(row);
        }
        rows.join("\r\n")
    }
    fn selection_at(&self, column: u16, row: u16, columns: u16, lines: u16) -> Option<usize> {
        if self.command_strip.load(Ordering::Relaxed) {
            return strip_selection_at(
                self.get_values(),
                self.selected,
                column,
                row,
                columns,
                lines,
            );
        }
        let stacked = columns < 58 && lines >= 2;
        let (start, n) = self.visible(usize::from(lines).saturating_sub(usize::from(stacked)));
        let mut r = usize::from(row);
        let pos = self.selected.saturating_sub(start);
        if stacked
            && self
                .get_values()
                .get(self.selected)
                .is_some_and(|s| s.description.is_some())
            && r > pos
        {
            if r == pos + 1 {
                return None;
            }
            r -= 1;
        }
        let v = self.get_values().get(start + r)?;
        let width = usize::from(columns.saturating_sub(1));
        let titles = label_width(&self.get_values()[start..start + n], stacked, width);
        let size = super::listing::inline(&v.value).width().min(titles);
        (r < n && (1..(3 + size).min(width)).contains(&usize::from(column))).then_some(start + r)
    }
}

// Aligned to terminal cells, with Reedline still owning completion and focus.
const STRIP_ROWS: u16 = 5;
const TAB_GAP: usize = 2;

pub(super) fn is_command_draft(line: &str) -> bool {
    line.strip_prefix('/')
        .is_some_and(|rest| !rest.starts_with('/') && !rest.contains(char::is_whitespace))
}
struct StripTab {
    index: usize,
    column: usize,
    label: String,
}
fn strip_indent(width: usize) -> usize {
    if width >= 18 {
        4
    } else if width >= 6 {
        1
    } else {
        0
    }
}
fn strip_tabs(values: &[Suggestion], selected: usize, columns: usize) -> Vec<StripTab> {
    let width = columns.saturating_sub(1);
    let indent = strip_indent(width);
    let budget = width.saturating_sub(indent);
    if budget < 3 || selected >= values.len() {
        return Vec::new();
    }
    let names = values
        .iter()
        .map(|value| listing::inline(&value.value))
        .collect::<Vec<_>>();
    // Keep the first five on a wide terminal; as selection moves, slide them
    // left. In a split pane, discard preceding tabs until the selection fits.
    let mut start = selected.saturating_sub(usize::from(MENU_ROWS) - 2);
    while start < selected
        && names[start..=selected]
            .iter()
            .map(|name| name.width() + 2)
            .sum::<usize>()
            + (selected - start) * TAB_GAP
            > budget
    {
        start += 1;
    }
    let mut column = indent;
    let mut tabs = Vec::new();
    for (index, name) in names
        .iter()
        .enumerate()
        .skip(start)
        .take(usize::from(MENU_ROWS))
    {
        let room = width.saturating_sub(column);
        if room < 3 || (index != selected && name.width() + 2 > room) {
            break;
        }
        let label = markdown::clip(name, room - 2).to_owned();
        let size = label.width() + 2;
        tabs.push(StripTab {
            index,
            column,
            label,
        });
        column += size + TAB_GAP;
    }
    tabs
}
fn strip_text(
    values: &[Suggestion],
    selected: usize,
    columns: usize,
    lines: u16,
    ansi: bool,
) -> String {
    if lines == 0 {
        return String::new();
    }
    let tabs = strip_tabs(values, selected, columns);
    let Some(active) = tabs.iter().find(|tab| tab.index == selected) else {
        return String::new();
    };
    let width = columns.saturating_sub(1);
    let mut commands = String::new();
    let mut column = 0;
    for tab in &tabs {
        commands.push_str(&" ".repeat(tab.column - column));
        let sel = tab.index == selected;
        if ansi {
            let paint = if sel { "48;5;236;1;" } else { "" };
            commands.push_str(&format!("\x1b[{paint}38;5;{ACCENT}m {} \x1b[0m", tab.label));
        } else {
            let marker = if sel { ">" } else { " " };
            commands.push_str(&format!("{marker}{} ", tab.label));
        }
        column = tab.column + tab.label.width() + 2;
    }
    let mut rows = Vec::new();
    if lines >= STRIP_ROWS {
        rows.push(String::new());
    }
    rows.push(commands);
    if lines >= 2
        && let Some(note) = values[selected].description.as_deref()
    {
        let note = listing::inline(note);
        // Prefer anchoring beneath the tab. Pull left only when the text
        // would otherwise run off the right edge.
        let min_room = note.width().min(width / 2);
        let col = (active.column + 1).min(width - min_room);
        let text = markdown::clip(&note, width - col);
        let indent = " ".repeat(col);
        rows.push(if ansi {
            format!("{indent}\x1b[38;5;249m{text}\x1b[0m")
        } else {
            format!("{indent}{text}")
        });
    }
    if lines >= 3 {
        let inset = strip_indent(width);
        let keys = hint_keys::fit(
            &[("←→", "browse"), ("Enter", "select"), ("Esc", "dismiss")],
            width.saturating_sub(inset),
            ansi,
        );
        if !keys.is_empty() {
            if lines >= 4 {
                rows.push(String::new());
            }
            rows.push(format!("{}{keys}", " ".repeat(inset)));
        }
    }
    rows.join("\r\n")
}
fn strip_selection_at(
    values: &[Suggestion],
    selected: usize,
    column: u16,
    row: u16,
    columns: u16,
    lines: u16,
) -> Option<usize> {
    if lines == 0 || row != u16::from(lines >= STRIP_ROWS) {
        return None;
    }
    let x = usize::from(column);
    strip_tabs(values, selected, usize::from(columns))
        .iter()
        .find(|tab| (tab.column..tab.column + tab.label.width() + 2).contains(&x))
        .map(|tab| tab.index)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn commands() -> Vec<Suggestion> {
        [
            ("/help", "commands and keys"),
            ("/new", "start a new session"),
            ("/clear", "clear screen"),
            ("/sessions", "list recent sessions"),
            ("/resume", "<id>  continue a stored session"),
            ("/effort", "set reasoning effort"),
            ("/permissions", "show permissions"),
        ]
        .into_iter()
        .map(|(value, description)| Suggestion {
            value: value.to_owned(),
            description: Some(description.to_owned()),
            ..Suggestion::default()
        })
        .collect()
    }
    #[test]
    fn no_completions_draws_nothing() {
        let palette = Palette::new(IdeMenu::default(), Arc::new(AtomicBool::new(false)));
        assert_eq!(palette.menu_string(5, true), "");
        assert_eq!(palette.menu_string(1, false), "");
        assert_eq!(palette.selection_at(4, 0, 42, 5), None);
    }

    #[test]
    fn strip_is_for_command_names_only() {
        for d in ["/", "/se", "/sessions"] {
            assert!(is_command_draft(d));
        }
        for d in [
            "",
            "hi",
            "@file",
            "//hello",
            "/cd ",
            "/cd C:",
            "/resume\n42",
        ] {
            assert!(!is_command_draft(d));
        }
    }

    #[test]
    fn strip_description_stays_below_selected_tab_and_hints_stay_at_bottom() {
        let options = commands();
        let painted = strip_text(&options, 3, 82, STRIP_ROWS, true);
        let text = markdown::clean(&painted);
        let rows: Vec<_> = text.lines().collect();
        assert_eq!(rows.len(), usize::from(STRIP_ROWS));
        assert_eq!(rows[0], "");
        assert!(rows[1].contains("/help"));
        assert!(rows[1].contains("/resume"));
        assert_eq!(
            rows[1].find("/sessions"),
            rows[2].find("list recent sessions")
        );
        assert!(painted.contains("\x1b[48;5;236;1;38;5;108m /sessions "));
        assert!(rows[4].contains("←→  browse"));
        assert!(rows[4].contains("Esc"));
    }

    #[test]
    fn strip_keeps_selected_tab_visible_and_clickable_without_wrapping() {
        let options = commands();
        for columns in 4..=82 {
            for selected in 0..options.len() {
                let tabs = strip_tabs(&options, selected, columns);
                let active = tabs.iter().find(|t| t.index == selected).unwrap();
                for room in 1..=STRIP_ROWS {
                    let rendered = strip_text(&options, selected, columns, room, false);
                    assert!(rendered.contains('>'));
                    assert!(rendered.lines().count() <= usize::from(room));
                    assert!(rendered.lines().all(|l| l.width() < columns));
                    let row = u16::from(room >= STRIP_ROWS);
                    assert_eq!(
                        strip_selection_at(
                            &options,
                            selected,
                            active.column as u16,
                            row,
                            columns as u16,
                            room
                        ),
                        Some(selected)
                    );
                    assert_eq!(
                        strip_selection_at(
                            &options,
                            selected,
                            active.column as u16,
                            row + 1,
                            columns as u16,
                            room
                        ),
                        None
                    );
                }
            }
        }
        assert_eq!(strip_tabs(&options, 3, 42).last().unwrap().index, 3);
    }
}
