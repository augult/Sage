//! Own the cells we draw, but let Reedline accept completions and edit spans.
use super::{ACCENT, MENU_ROWS, markdown};
use reedline::{Completer, Editor, IdeMenu, Menu, MenuEvent, MenuSettings, Painter, Suggestion};
use unicode_width::UnicodeWidthStr;

pub(super) struct Palette {
    inner: IdeMenu,
    selected: usize,
    columns: usize,
}
impl Palette {
    pub fn new(inner: IdeMenu) -> Self {
        Self {
            inner,
            selected: 0,
            columns: 80,
        }
    }
    fn visible(&self, n: usize) -> (usize, usize) {
        let n = n.min(usize::from(MENU_ROWS)).min(self.get_values().len());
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
    }
    fn replace_in_buffer(&self, e: &mut Editor) {
        self.inner.replace_in_buffer(e);
    }
    fn menu_required_lines(&self, columns: u16) -> u16 {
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
