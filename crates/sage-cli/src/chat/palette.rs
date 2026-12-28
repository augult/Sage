//! Own the cells we draw, but let Reedline accept completions and edit spans.
use super::{MENU_ROWS, hint_keys, listing, markdown, theme};
use reedline::{Completer, Editor, IdeMenu, Menu, MenuEvent, MenuSettings, Painter, Suggestion};
use unicode_width::UnicodeWidthStr;

/// Commands shown at once; the rest scroll into view.
const LIST_ROWS: usize = 8;
/// The widest the inside of the list gets: every command with what it takes.
const MAX_INSIDE: usize = 80;
/// Narrower than this, the list goes without a border.
const MIN_INSIDE: usize = 14;

pub(super) struct Palette {
    inner: IdeMenu,
    selected: usize,
    columns: usize,
    screen_rows: usize,
    /// Completing a command name: the list gets a title and its own keys.
    commands: bool,
}
impl Palette {
    pub fn new(inner: IdeMenu) -> Self {
        Self {
            inner,
            selected: 0,
            columns: 80,
            screen_rows: 24,
            commands: false,
        }
    }
    fn frame(&self, columns: usize, lines: u16) -> Frame {
        Frame::new(
            self.get_values(),
            self.selected,
            columns,
            lines,
            self.screen_rows,
            self.commands,
        )
    }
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
            self.commands = false;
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
            self.commands = false;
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
        self.screen_rows = usize::from(p.screen_height());
        self.selected = self
            .selected
            .min(self.inner.get_values().len().saturating_sub(1));
        self.inner.set_selection(self.selected);
        self.commands = is_command_draft(e.get_buffer());
    }
    fn replace_in_buffer(&self, e: &mut Editor) {
        self.inner.replace_in_buffer(e);
    }
    fn menu_required_lines(&self, _columns: u16) -> u16 {
        list_rows(self.get_values().len(), self.screen_rows, self.commands) as u16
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
        list_text(
            self.get_values(),
            self.selected,
            &self.frame(self.columns, lines),
            self.columns,
            ansi,
        )
    }
    fn selection_at(&self, column: u16, row: u16, columns: u16, lines: u16) -> Option<usize> {
        let columns = usize::from(columns);
        self.frame(columns, lines)
            .entry_at(usize::from(column), usize::from(row), columns)
    }
}

pub(super) fn is_command_draft(line: &str) -> bool {
    line.strip_prefix('/')
        .is_some_and(|rest| !rest.starts_with('/') && !rest.contains(char::is_whitespace))
}

/// Entries shown at once out of `count`. A short screen shows fewer commands,
/// so that the conversation above stays in view.
fn shown(count: usize, screen_rows: usize, commands: bool) -> usize {
    let most = if commands {
        screen_rows.saturating_sub(14).clamp(3, LIST_ROWS)
    } else {
        usize::from(MENU_ROWS)
    };
    count.min(most)
}

/// Rows the list takes under the input: its entries, the border around them,
/// and for commands the keys.
pub(super) fn list_rows(count: usize, screen_rows: usize, commands: bool) -> usize {
    match shown(count, screen_rows, commands) {
        0 => 0,
        entries => entries + 2 + usize::from(commands),
    }
}

/// Where each part of the list goes in the rows Reedline gives it.
struct Frame {
    count: usize,
    /// The first entry in view, and how many are.
    start: usize,
    entries: usize,
    /// Whether there is room for a border, and the cells between its sides.
    boxed: bool,
    inside: usize,
    commands: bool,
    keys: bool,
    /// The cells of a row of the screen the list may use.
    free: usize,
    /// The column of the names, and the cells a note may take after it.
    name_room: usize,
    note_room: usize,
}

impl Frame {
    fn new(
        values: &[Suggestion],
        selected: usize,
        columns: usize,
        lines: u16,
        screen_rows: usize,
        commands: bool,
    ) -> Self {
        let count = values.len();
        let lines = usize::from(lines);
        // The last column of the terminal stays free.
        let free = columns.saturating_sub(theme::margin(columns) + 1);
        let wanted = shown(count, screen_rows, commands);
        let boxed = free >= MIN_INSIDE + 2 && lines >= 3 && wanted > 0;
        let keys = boxed && commands && lines >= 4;
        let entries = if boxed {
            wanted.min(lines - 2 - usize::from(keys))
        } else {
            wanted.min(lines)
        };
        let start = (selected + 1).saturating_sub(entries);
        // The most the inside can be, which decides where notes are cut.
        let most = if boxed {
            (free - 2).min(MAX_INSIDE)
        } else {
            free
        };
        // One column for every entry, so that scrolling does not move the notes.
        let name = |value: &Suggestion| listing::inline(&value.value).width();
        let longest = values.iter().map(name).max().unwrap_or(0);
        let name_room = longest.min(most.saturating_sub(4));
        let note_room = most.saturating_sub(name_room + 7);
        // The box hugs what is in view: its widest row, with one free cell at
        // the right like the one at the left.
        let in_view = || values.iter().skip(start).take(entries);
        let note = in_view()
            .filter_map(|value| value.description.as_deref())
            .map(|note| {
                let (about, args) = note_parts(note, note_room);
                about.width() + args.width()
            })
            .max()
            .filter(|_| note_room >= 8);
        let inside = match note {
            _ if !boxed => free,
            Some(note) => (name_room + note + 7).clamp(MIN_INSIDE, most),
            None => (in_view().map(name).max().unwrap_or(0) + 4).clamp(MIN_INSIDE, most),
        };
        Self {
            count,
            start,
            entries,
            boxed,
            inside,
            commands,
            keys,
            free,
            name_room,
            note_room,
        }
    }

    /// The entry drawn at a cell of the list.
    fn entry_at(&self, column: usize, row: usize, columns: usize) -> Option<usize> {
        let border = usize::from(self.boxed);
        let row = row.checked_sub(border)?;
        let left = theme::margin(columns) + border;
        (row < self.entries && (left..left + self.inside).contains(&column))
            .then_some(self.start + row)
    }
}

/// `<id>  continue a stored session` as what the command takes and what it does.
fn split_note(note: &str) -> (&str, &str) {
    match note.split_once("  ") {
        Some((args, about)) if args.starts_with(['<', '[']) => (args, about),
        _ => ("", note),
    }
}

/// What a row shows of its note in `room` cells: what the command does, cut if
/// it must be, then what it takes where that fits too.
fn note_parts(note: &str, room: usize) -> (String, String) {
    let (args, about) = split_note(note);
    let about = theme::fit(&listing::inline(about), room);
    let args = listing::inline(args);
    let args = if !args.is_empty() && about.width() + args.width() + 2 <= room {
        format!("  {args}")
    } else {
        String::new()
    };
    (about, args)
}

/// The completions, one to a row.
fn list_text(
    values: &[Suggestion],
    selected: usize,
    frame: &Frame,
    columns: usize,
    ansi: bool,
) -> String {
    if frame.entries == 0 {
        return String::new();
    }
    let style = |code: &str, text: &str| {
        if ansi && !code.is_empty() && !text.is_empty() {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_owned()
        }
    };
    let edge = |text: &str| style(&theme::LINE.fg(), text);
    let indent = theme::indent(columns);
    let inside = frame.inside;
    let (name_room, note_room) = (frame.name_room, frame.note_room);

    let mut rows = Vec::new();
    if frame.boxed {
        let title = if frame.commands { " commands " } else { "" };
        let bar = "─".repeat(inside.saturating_sub(title.width() + 1));
        rows.push(format!(
            "{indent}{}{}{}",
            edge("╭─"),
            style(&theme::MUTED.fg(), title),
            edge(&format!("{bar}╮")),
        ));
    }
    for (index, value) in values
        .iter()
        .enumerate()
        .skip(frame.start)
        .take(frame.entries)
    {
        let chosen = index == selected;
        // The chosen row is filled from border to border.
        let paint = |code: &str, text: &str| {
            if !chosen {
                style(code, text)
            } else if code.is_empty() {
                style(&theme::SAGE_BACK.bg(), text)
            } else {
                style(&format!("{code};{}", theme::SAGE_BACK.bg()), text)
            }
        };
        let mark = markdown::clip(if chosen { " ❯ " } else { "   " }, inside);
        let name = listing::inline(&value.value);
        let name = markdown::clip(&name, name_room);
        let mut row = paint(&format!("1;{}", theme::SAGE.fg()), mark);
        row.push_str(&if chosen {
            paint("1", name)
        } else {
            paint(&theme::SAGE.fg(), name)
        });
        let mut used = mark.width() + name.width();
        // No room for notes that would be cut to a few letters.
        if note_room >= 8
            && let Some(note) = value.description.as_deref()
        {
            let (about, args) = note_parts(note, note_room);
            let (about_tone, args_tone) = if chosen {
                (theme::BODY, theme::MUTED)
            } else {
                (theme::MUTED, theme::DIM)
            };
            let gap = name_room - name.width() + 3;
            row.push_str(&paint("", &" ".repeat(gap)));
            row.push_str(&paint(&about_tone.fg(), &about));
            row.push_str(&paint(&args_tone.fg(), &args));
            used += gap + about.width() + args.width();
        }
        row.push_str(&paint("", &" ".repeat(inside.saturating_sub(used))));
        rows.push(if frame.boxed {
            format!("{indent}{}{row}{}", edge("│"), edge("│"))
        } else {
            format!("{indent}{row}")
        });
    }
    if frame.boxed {
        let place = if frame.count > frame.entries {
            format!(" {} of {} ", selected + 1, frame.count)
        } else {
            String::new()
        };
        let place = if place.width() < inside {
            place
        } else {
            String::new()
        };
        let bar = "─".repeat(inside.saturating_sub(place.width() + 1));
        rows.push(format!(
            "{indent}{}{}{}",
            edge(&format!("╰{bar}")),
            style(&theme::DIM.fg(), &place),
            edge("─╯"),
        ));
    }
    if frame.keys {
        // In the column of the list's own text, and free to be wider than it.
        let keys = hint_keys::fit(
            &[("↑↓", "browse"), ("Enter", "select"), ("Esc", "dismiss")],
            frame.free.saturating_sub(2),
            ansi,
        );
        rows.push(format!("{indent}  {keys}"));
    }
    rows.join("\r\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    fn commands() -> Vec<Suggestion> {
        [
            ("/help", "commands and keys"),
            ("/new", "start a new session"),
            ("/clear", "clear the screen and start a new session"),
            ("/sessions", "list recent sessions"),
            ("/resume", "<id>  continue a stored session"),
            ("/effort", "[auto|low|high|max]  how hard the model thinks"),
            (
                "/permissions",
                "[auto|ask]  act freely, or ask before every change",
            ),
        ]
        .into_iter()
        .map(|(value, description)| Suggestion {
            value: value.to_owned(),
            description: Some(description.to_owned()),
            ..Suggestion::default()
        })
        .collect()
    }

    fn draw(selected: usize, columns: usize, lines: u16, ansi: bool) -> (Frame, String) {
        let options = commands();
        let frame = Frame::new(&options, selected, columns, lines, 40, true);
        let text = list_text(&options, selected, &frame, columns, ansi);
        (frame, text)
    }

    #[test]
    fn no_completions_draws_nothing() {
        let palette = Palette::new(IdeMenu::default());
        assert_eq!(palette.menu_string(5, true), "");
        assert_eq!(palette.menu_string(1, false), "");
        assert_eq!(palette.selection_at(4, 0, 42, 5), None);
        assert_eq!(list_rows(0, 40, true), 0);
    }

    #[test]
    fn the_list_is_for_command_names_only() {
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
    fn a_short_screen_shows_fewer_commands() {
        assert_eq!(list_rows(24, 40, true), LIST_ROWS + 3);
        assert_eq!(list_rows(24, 20, true), 6 + 3);
        assert_eq!(list_rows(24, 10, true), 3 + 3);
        assert_eq!(list_rows(2, 40, true), 2 + 3);
        assert_eq!(list_rows(24, 40, false), usize::from(MENU_ROWS) + 2);
    }

    #[test]
    fn commands_go_down_a_box_with_the_chosen_one_marked() {
        let (frame, painted) = draw(4, 100, 11, true);
        let text = markdown::clean(&painted);
        let rows: Vec<_> = text.lines().collect();
        assert_eq!(rows.len(), 10);
        assert!(rows[0].starts_with("   ╭─ commands ─"), "{rows:?}");
        for (row, name) in rows[1..8].iter().zip([
            "/help",
            "/new",
            "/clear",
            "/sessions",
            "/resume",
            "/effort",
            "/permissions",
        ]) {
            assert!(row.contains(name), "{rows:?}");
        }
        assert!(rows[5].contains("❯ /resume"));
        assert!(rows[5].contains("continue a stored session  <id>"));
        assert_eq!(text.matches('❯').count(), 1);
        // The notes start in one column, and the right edge lines up.
        let column = |row: &str, part: &str| row[..row.find(part).unwrap()].width();
        assert_eq!(
            column(rows[1], "commands and keys"),
            column(rows[5], "continue a stored session")
        );
        assert!(rows[..9].iter().all(|row| row.width() == rows[0].width()));
        // The widest entry has one space beside each border, and no more.
        assert!(rows[7].ends_with("[auto|ask] │"), "{rows:?}");
        assert!(rows[1].starts_with("   │   /help"), "{rows:?}");
        // Only what is in view counts.
        let (_, top) = draw(0, 100, 6, false);
        assert!(
            top.lines().any(|row| row.ends_with("a new session │")),
            "{top}"
        );
        assert!(rows[8].starts_with("   ╰") && rows[8].ends_with("─╯"));
        assert!(rows[9].contains("↑↓") && rows[9].contains("Esc"));
        assert!(painted.contains(&theme::SAGE_BACK.bg()));
        assert_eq!(frame.entry_at(5, 5, 100), Some(4));
        assert_eq!(frame.entry_at(5, 0, 100), None);
        assert_eq!(frame.entry_at(5, 8, 100), None);
        assert_eq!(frame.entry_at(1, 5, 100), None);
        // With less room than entries, the list says where it is.
        let (_, few) = draw(5, 100, 6, false);
        assert!(few.contains("6 of 7") && few.contains("❯ /effort"), "{few}");
        assert!(!few.contains("/help") && !few.contains('\x1b'));
    }

    #[test]
    fn the_chosen_command_stays_in_view_and_clickable_without_wrapping() {
        let count = commands().len();
        for columns in 4..=100 {
            for selected in 0..count {
                for lines in 1..=12 {
                    let (frame, painted) = draw(selected, columns, lines, true);
                    let text = markdown::clean(&painted);
                    let rows: Vec<_> = text.lines().collect();
                    assert!(
                        rows.len() <= usize::from(lines),
                        "{columns} {lines}: {rows:?}"
                    );
                    assert!(
                        rows.iter().all(|row| row.width() < columns),
                        "{columns} {lines}: {rows:?}"
                    );
                    let at = usize::from(frame.boxed) + selected - frame.start;
                    assert!(rows[at].contains('❯'), "{columns} {lines}: {rows:?}");
                    let column = theme::margin(columns) + usize::from(frame.boxed);
                    assert_eq!(frame.entry_at(column, at, columns), Some(selected));
                }
            }
        }
    }
}
