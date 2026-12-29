//! Own the cells we draw, but let Reedline accept completions and edit spans.
use super::{COMMANDS, MENU_ROWS, Shared, hint_keys, listing, markdown, theme};
use std::cell::Cell;

use reedline::{
    Completer, Editor, IdeMenu, Menu, MenuEvent, MenuSettings, MouseButton, Painter, ReedlineEvent,
    Suggestion,
};
use unicode_width::UnicodeWidthStr;

/// Commands shown at once; the rest scroll into view.
const LIST_ROWS: usize = 8;
/// The widest the inside of the list gets: every command with what it takes.
const MAX_INSIDE: usize = 80;
/// Narrower than this, the list goes without a border.
const MIN_INSIDE: usize = 14;

/// The keys of the list of commands, and of the list of files.
pub(super) const KEYS: &[(&str, &str)] =
    &[("↑↓", "browse"), ("Enter", "select"), ("Esc", "dismiss")];
pub(super) const FILE_KEYS: &[(&str, &str)] =
    &[("↑↓", "browse"), ("Enter", "attach"), ("Esc", "dismiss")];

/// What the list completes.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Kind {
    Commands,
    Files,
    /// What a command takes: the status line under it explains that.
    #[default]
    Values,
}

impl Kind {
    fn title(self) -> &'static str {
        match self {
            Kind::Commands => " commands ",
            Kind::Files => " files ",
            Kind::Values => "",
        }
    }

    fn keys(self) -> Option<&'static [(&'static str, &'static str)]> {
        match self {
            Kind::Commands => Some(KEYS),
            Kind::Files => Some(FILE_KEYS),
            Kind::Values => None,
        }
    }
}

/// Where the list goes. Under the input while the screen has free rows there.
/// Otherwise it covers the end of the conversation, so that opening it moves
/// neither the conversation nor the input.
#[derive(Default)]
pub(super) struct Place {
    pub open: bool,
    /// The arrows or the mouse chose the entry, not the list itself.
    pub picked: bool,
    /// The conversation's rows, when the list covers the last of them.
    over: Option<usize>,
    /// The columns of the conversation, where a panel stands beside it.
    beside: Option<usize>,
    /// The list as drawn there, and the row of the screen it starts on.
    drawn: Option<(usize, usize, Frame)>,
    pressed: Option<usize>,
}

/// Has Reedline take the entry that `Place::press` found.
pub(super) const PRESSED: ReedlineEvent = ReedlineEvent::Mouse {
    column: 0,
    row: u16::MAX,
    button: MouseButton::Left,
};

impl Place {
    /// Set as the conversation is drawn, before the list is.
    pub fn put(&mut self, over: Option<usize>, beside: Option<usize>) {
        self.over = over;
        self.beside = beside;
        self.drawn = None;
    }

    pub fn over(&self) -> bool {
        self.over.is_some()
    }

    /// A press on the rows the list covers, and whether it hit an entry.
    pub fn press(&mut self, column: u16, row: u16) -> Option<bool> {
        let (top, columns, frame) = self.drawn.as_ref()?;
        let row = usize::from(row).checked_sub(*top)?;
        if row >= frame.entries + 2 * usize::from(frame.boxed) {
            return None;
        }
        self.pressed = frame.entry_at(usize::from(column), row, *columns);
        Some(self.pressed.is_some())
    }
}

pub(super) struct Palette {
    inner: IdeMenu,
    view: Shared,
    selected: usize,
    /// The first entry in view as last drawn.
    start: Cell<usize>,
    columns: usize,
    screen_rows: usize,
    kind: Kind,
}
impl Palette {
    pub fn new(inner: IdeMenu, view: Shared) -> Self {
        Self {
            inner,
            view,
            selected: 0,
            start: Cell::new(0),
            columns: 80,
            screen_rows: 24,
            kind: Kind::Values,
        }
    }
    fn frame(&self, columns: usize, lines: u16, keys: bool) -> Frame {
        let frame = Frame::new(
            self.get_values(),
            self.selected,
            columns,
            lines,
            self.screen_rows,
            self.kind,
            keys,
        )
        .scrolled(self.start.get(), self.selected);
        self.start.set(frame.start);
        frame
    }

    fn sync(&self) {
        self.view.lock().unwrap().place.open = self.inner.is_active();
    }

    /// The list on the last of the conversation's `end` rows, with a blank row
    /// above it.
    fn over_text(&self, end: usize, ansi: bool) -> String {
        let room = u16::try_from(end.saturating_sub(1)).unwrap_or(u16::MAX);
        let beside = self.view.lock().unwrap().place.beside;
        let columns = beside.unwrap_or(self.columns);
        let frame = self.frame(columns, room, false);
        let text = list_text(self.get_values(), self.selected, &frame, columns, ansi);
        if text.is_empty() {
            return text;
        }
        let rows: Vec<_> = std::iter::once("").chain(text.split("\r\n")).collect();
        let top = end.saturating_sub(rows.len());
        // Rows of the screen count from one. Each is cleared to its end, or to the panel.
        let clear = beside.map_or("\x1b[2K".into(), |cells| format!("\x1b[{cells}X"));
        let drawn = rows
            .iter()
            .enumerate()
            .map(|(i, row)| format!("\x1b[{};1H{clear}{row}", top + i + 1))
            .collect();
        self.view.lock().unwrap().place.drawn = Some((top + 1, columns, frame));
        drawn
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
            self.kind = Kind::Values;
        }
        self.sync();
    }
    fn clear_input(&mut self) {
        self.inner.clear_input();
    }
    fn menu_event(&mut self, event: MenuEvent) {
        let n = self.inner.get_values().len().max(1);
        self.selected = match &event {
            MenuEvent::NextElement | MenuEvent::MoveDown | MenuEvent::MoveRight => {
                (self.selected + 1).min(n - 1)
            }
            MenuEvent::PreviousElement | MenuEvent::MoveUp | MenuEvent::MoveLeft => {
                self.selected.saturating_sub(1)
            }
            MenuEvent::NextPage => (self.selected + usize::from(MENU_ROWS)).min(n - 1),
            MenuEvent::PreviousPage => self.selected.saturating_sub(usize::from(MENU_ROWS)),
            _ => 0,
        };
        if matches!(event, MenuEvent::Deactivate) {
            self.kind = Kind::Values;
        }
        self.view.lock().unwrap().place.picked = matches!(
            event,
            MenuEvent::NextElement
                | MenuEvent::PreviousElement
                | MenuEvent::MoveUp
                | MenuEvent::MoveDown
                | MenuEvent::MoveLeft
                | MenuEvent::MoveRight
                | MenuEvent::NextPage
                | MenuEvent::PreviousPage
        );
        self.inner.menu_event(event);
        self.sync();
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
        let first = self.inner.get_values().first();
        let file = first.and_then(|v| e.get_buffer().get(v.span.start..));
        self.kind = if is_command_draft(e.get_buffer()) {
            Kind::Commands
        } else if file.is_some_and(|token| token.starts_with('@')) {
            Kind::Files
        } else {
            Kind::Values
        };
    }
    fn replace_in_buffer(&self, e: &mut Editor) {
        self.inner.replace_in_buffer(e);
    }
    fn menu_required_lines(&self, _columns: u16) -> u16 {
        if self.view.lock().unwrap().place.over() {
            return 0;
        }
        rows_for(self.get_values().len(), self.screen_rows, self.kind) as u16
    }
    fn get_values(&self) -> &[Suggestion] {
        self.inner.get_values()
    }
    fn set_selection(&mut self, i: usize) {
        if i < self.get_values().len() {
            self.selected = i;
            self.inner.set_selection(i);
            self.view.lock().unwrap().place.picked = true;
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
        let over = self.view.lock().unwrap().place.over;
        if let Some(end) = over {
            return self.over_text(end, ansi);
        }
        list_text(
            self.get_values(),
            self.selected,
            &self.frame(self.columns, lines, self.kind.keys().is_some()),
            self.columns,
            ansi,
        )
    }
    fn selection_at(&self, column: u16, row: u16, columns: u16, lines: u16) -> Option<usize> {
        {
            let place = &mut self.view.lock().unwrap().place;
            if place.over() {
                return place.pressed.take();
            }
        }
        let columns = usize::from(columns);
        self.frame(columns, lines, self.kind.keys().is_some())
            .entry_at(usize::from(column), usize::from(row), columns)
    }
}

pub(super) fn is_command_draft(line: &str) -> bool {
    line.strip_prefix('/')
        .is_some_and(|rest| !rest.starts_with('/') && !rest.contains(char::is_whitespace))
}

/// Entries shown at once out of `count`. A short screen shows fewer commands,
/// so that the conversation above stays in view.
fn shown(count: usize, screen_rows: usize, kind: Kind) -> usize {
    let most = if kind == Kind::Commands {
        screen_rows.saturating_sub(14).clamp(3, LIST_ROWS)
    } else {
        usize::from(MENU_ROWS)
    };
    count.min(most)
}

/// Rows the list takes under the input: its entries, the border around them,
/// and its keys, if it has any.
fn rows_for(count: usize, screen_rows: usize, kind: Kind) -> usize {
    match shown(count, screen_rows, kind) {
        0 => 0,
        entries => entries + 2 + usize::from(kind.keys().is_some()),
    }
}

/// The most rows any list takes.
pub(super) fn most_rows(screen_rows: usize) -> usize {
    let most = |count, kind| rows_for(count, screen_rows, kind);
    most(COMMANDS.len(), Kind::Commands).max(most(usize::MAX, Kind::Files))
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
    kind: Kind,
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
        kind: Kind,
        keys: bool,
    ) -> Self {
        let count = values.len();
        let lines = usize::from(lines);
        // The last column of the terminal stays free.
        let free = columns.saturating_sub(theme::margin(columns) + 1);
        let wanted = shown(count, screen_rows, kind);
        let boxed = free >= MIN_INSIDE + 2 && lines >= 3 && wanted > 0;
        let keys = boxed && keys && lines >= 4;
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
        // The box fits its widest row, with one free cell at the right like the
        // one at the left. That counts every row there can be, so that neither
        // scrolling nor typing changes how the list looks.
        let all: Vec<(String, String)> = if kind == Kind::Commands {
            let row = |c: &super::Command| (format!("/{}", c.name), c.note());
            COMMANDS.iter().map(row).collect()
        } else {
            let row = |v: &Suggestion| {
                (
                    v.display_value().to_owned(),
                    v.description.clone().unwrap_or_default(),
                )
            };
            values.iter().map(row).collect()
        };
        let longest = all
            .iter()
            .map(|(name, _)| listing::inline(name).width())
            .max()
            .unwrap_or(0);
        let name_room = longest.min(most.saturating_sub(4));
        let note_room = most.saturating_sub(name_room + 7);
        let note = all
            .iter()
            .filter(|(_, note)| !note.is_empty())
            .map(|(_, note)| {
                let (about, args) = note_parts(note, note_room);
                about.width() + args.width()
            })
            .max()
            .filter(|_| note_room >= 8);
        let inside = match note {
            _ if !boxed => free,
            Some(note) => (name_room + note + 7).clamp(MIN_INSIDE, most),
            None => (name_room + 4).clamp(MIN_INSIDE, most),
        };
        Self {
            count,
            start,
            entries,
            boxed,
            inside,
            kind,
            keys,
            free,
            name_room,
            note_room,
        }
    }

    /// Scrolls from where the list was, no farther than the chosen entry needs:
    /// the mark moves through the rows in view before the rows move.
    fn scrolled(mut self, from: usize, selected: usize) -> Self {
        if self.entries > 0 {
            let lowest = (selected + 1).saturating_sub(self.entries);
            self.start = from
                .min(self.count - self.entries)
                .clamp(lowest, selected.max(lowest));
        }
        self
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
        let title = frame.kind.title();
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
        let name = listing::inline(value.display_value());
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
            frame.kind.keys().unwrap_or(KEYS),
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
    /// Every command the list has, or the first few.
    fn commands(count: usize) -> Vec<Suggestion> {
        COMMANDS
            .iter()
            .take(count)
            .map(|c| Suggestion {
                value: format!("/{}", c.name),
                description: Some(c.note()),
                ..Suggestion::default()
            })
            .collect()
    }

    fn draw(selected: usize, columns: usize, lines: u16, ansi: bool) -> (Frame, String) {
        let options = commands(7);
        let frame = Frame::new(&options, selected, columns, lines, 40, Kind::Commands, true);
        let text = list_text(&options, selected, &frame, columns, ansi);
        (frame, text)
    }

    #[test]
    fn files_are_listed_by_their_plain_names_with_a_title_and_keys() {
        let files = [
            ("@\"price list.csv\"", "price list.csv"),
            ("@docs/pricing.md", "docs/pricing.md"),
        ]
        .map(|(value, shown)| Suggestion {
            value: value.into(),
            display_override: Some(shown.into()),
            ..Suggestion::default()
        });
        let lines = rows_for(files.len(), 40, Kind::Files) as u16;
        let frame = Frame::new(&files, 0, 100, lines, 40, Kind::Files, true);
        let text = list_text(&files, 0, &frame, 100, false);
        let rows: Vec<_> = text.split("\r\n").collect();
        assert_eq!(rows.len(), usize::from(lines));
        assert!(rows[0].contains("╭─ files ─"), "{text}");
        assert!(
            rows[1].contains("❯ price list.csv ") && !text.contains('@'),
            "{text}"
        );
        assert!(rows[4].contains("[Enter] attach"), "{text}");
    }

    #[test]
    fn no_completions_draws_nothing() {
        let palette = Palette::new(IdeMenu::default(), Shared::default());
        assert_eq!(palette.menu_string(5, true), "");
        assert_eq!(palette.menu_string(1, false), "");
        assert_eq!(palette.selection_at(4, 0, 42, 5), None);
        assert_eq!(rows_for(0, 40, Kind::Commands), 0);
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
        assert_eq!(rows_for(24, 40, Kind::Commands), LIST_ROWS + 3);
        assert_eq!(rows_for(24, 20, Kind::Commands), 6 + 3);
        assert_eq!(rows_for(24, 10, Kind::Commands), 3 + 3);
        assert_eq!(rows_for(2, 40, Kind::Commands), 2 + 3);
        assert_eq!(rows_for(24, 40, Kind::Values), usize::from(MENU_ROWS) + 2);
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
            "/rename",
            "/connect",
        ]) {
            assert!(row.contains(name), "{rows:?}");
        }
        assert!(rows[5].contains("❯ /resume"));
        assert!(rows[5].contains("reopen a session  <id>"));
        assert_eq!(text.matches('❯').count(), 1);
        // The notes start in one column, and the right edge lines up.
        let column = |row: &str, part: &str| row[..row.find(part).unwrap()].width();
        assert_eq!(
            column(rows[1], "list commands and keys"),
            column(rows[5], "reopen a session")
        );
        assert!(rows[..9].iter().all(|row| row.width() == rows[0].width()));
        // The widest entry has one space beside each border, and no more.
        assert!(rows[7].ends_with("<provider|url> │"), "{rows:?}");
        assert!(rows[1].starts_with("   │   /help"), "{rows:?}");
        assert!(rows[8].starts_with("   ╰") && rows[8].ends_with("─╯"));
        assert!(rows[9].contains("↑↓") && rows[9].contains("Esc"));
        assert!(painted.contains(&theme::SAGE_BACK.bg()));
        assert_eq!(frame.entry_at(5, 5, 100), Some(4));
        assert_eq!(frame.entry_at(5, 0, 100), None);
        assert_eq!(frame.entry_at(5, 8, 100), None);
        assert_eq!(frame.entry_at(1, 5, 100), None);
        // With less room than entries, the list says where it is.
        let (_, few) = draw(5, 100, 6, false);
        assert!(few.contains("6 of 7") && few.contains("❯ /rename"), "{few}");
        assert!(!few.contains("/help") && !few.contains('\x1b'));
    }

    #[test]
    fn typing_and_scrolling_leave_the_list_as_wide_as_it_was() {
        let all = commands(COMMANDS.len());
        let wide = |values: &[Suggestion], selected| {
            let frame = Frame::new(values, selected, 100, 11, 40, Kind::Commands, true);
            (frame.inside, frame.name_room)
        };
        let first = wide(&all, 0);
        for selected in 0..all.len() {
            assert_eq!(wide(&all, selected), first);
            assert_eq!(wide(&all[selected..=selected], 0), first);
        }
        // The first page has a row that fills the box.
        let frame = Frame::new(&all, 0, 100, 11, 40, Kind::Commands, true);
        let text = list_text(&all, 0, &frame, 100, false);
        assert!(text.lines().any(|row| row.ends_with("<provider|url> │")));
    }

    #[test]
    fn the_mark_moves_through_the_rows_in_view_before_they_scroll() {
        let all = commands(COMMANDS.len());
        let last = all.len() - 1;
        let step = |from, selected| {
            Frame::new(&all, selected, 100, 11, 40, Kind::Commands, true)
                .scrolled(from, selected)
                .start
        };
        let mut start = 0;
        for selected in 0..=last {
            start = step(start, selected);
            assert_eq!(start, (selected + 1).saturating_sub(LIST_ROWS));
        }
        // Back up: the rows stay until the mark is on the first of them.
        for selected in (0..last).rev() {
            start = step(start, selected);
            assert_eq!(start, selected.min(last + 1 - LIST_ROWS));
        }
    }

    #[test]
    fn a_press_on_a_list_over_the_conversation_picks_what_is_drawn_there() {
        let values = commands(7);
        let mut place = Place::default();
        assert_eq!(place.press(5, 5), None);
        place.put(Some(20), None);
        let frame = Frame::new(&values, 0, 100, 19, 40, Kind::Commands, false);
        place.drawn = Some((11, 100, frame));
        assert_eq!(place.press(5, 10), None);
        assert_eq!(place.press(5, 11), Some(false));
        assert_eq!(place.press(5, 13), Some(true));
        assert_eq!(place.pressed, Some(1));
        assert_eq!(place.press(5, 20), None);
        place.put(None, None);
        assert_eq!(place.press(5, 13), None);
    }

    #[test]
    fn the_chosen_command_stays_in_view_and_clickable_without_wrapping() {
        let count = commands(7).len();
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
