//! Lists to pick from and forms to fill in. Both take over the input of the
//! idle chat: a list looks and scrolls like the list of commands, with the
//! input as its search field, and a form stands where the input was.
use super::frame::{self, Row};
use super::theme::Tone;
use super::{Line, Paint, Shared, hint_keys, listing, markdown, theme};
use crossterm::event::{
    self as term, Event as TermEvent, KeyCode, KeyEventKind, KeyModifiers, MouseButton,
    MouseEventKind,
};
use crossterm::{cursor, execute, queue, terminal};
use std::io::{self, Write};
use std::time::Duration;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Entries shown at once; the rest scroll into view.
const LIST_ROWS: usize = 9;
/// The longest text a field or the search takes.
const MAX_TEXT: usize = 4096;

pub(super) struct Entry {
    pub name: String,
    pub note: String,
    pub note_tone: Tone,
    pub state: String,
    pub state_tone: Tone,
    /// Words that find the entry beside its name.
    pub search: String,
    /// Some entries are there to be seen only.
    pub enabled: bool,
}

impl Entry {
    pub fn new(name: &str, note: &str) -> Self {
        Self {
            name: listing::inline(name),
            note: listing::inline(note),
            note_tone: theme::MUTED,
            state: String::new(),
            state_tone: theme::DIM,
            search: String::new(),
            enabled: true,
        }
    }

    pub fn state(mut self, text: &str, tone: Tone) -> Self {
        self.state = listing::inline(text);
        self.state_tone = tone;
        self
    }

    fn matches(&self, words: &[String]) -> bool {
        let text = format!("{} {}", self.name, self.search).to_lowercase();
        words.iter().all(|word| text.contains(word))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Choice {
    Entry(usize),
    /// What was typed, where the list takes other names than its own.
    Typed(String),
}

pub(super) struct List<'a> {
    pub title: &'a str,
    /// What Enter does.
    pub enter: &'a str,
    pub entries: Vec<Entry>,
    /// The entry chosen at first.
    pub selected: usize,
    /// What taking the typed text itself does, if the list allows that.
    pub other: Option<&'a str>,
}

struct Raw;
impl Raw {
    fn enter() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        let _ = execute!(io::stderr(), term::EnableBracketedPaste);
        Ok(Self)
    }
}
impl Drop for Raw {
    fn drop(&mut self) {
        let _ = execute!(io::stderr(), term::DisableBracketedPaste);
        let _ = terminal::disable_raw_mode();
    }
}

/// One screen. Only the rows that differ from the last one are written.
#[derive(Debug, PartialEq, Eq)]
struct Frame {
    size: (u16, u16),
    rows: Vec<String>,
    cursor: Option<(usize, usize)>,
}

impl Frame {
    fn new(size: (u16, u16), mut rows: Vec<String>, cursor: Option<(usize, usize)>) -> Self {
        rows.resize(usize::from(size.1), String::new());
        Self { size, rows, cursor }
    }

    fn delta(&self, before: Option<&Self>) -> io::Result<Vec<u8>> {
        if before == Some(self) {
            return Ok(Vec::new());
        }
        let mut bytes = Vec::new();
        queue!(bytes, terminal::BeginSynchronizedUpdate, cursor::Hide)?;
        let old = before.filter(|old| old.size == self.size);
        for (i, row) in self.rows.iter().enumerate() {
            if old.and_then(|old| old.rows.get(i)) == Some(row) {
                continue;
            }
            queue!(bytes, cursor::MoveTo(0, i as u16))?;
            write!(bytes, "{row}\x1b[0m")?;
            queue!(bytes, terminal::Clear(terminal::ClearType::UntilNewLine))?;
        }
        if let Some((x, y)) = self.cursor
            && x < usize::from(self.size.0)
            && y < usize::from(self.size.1)
        {
            queue!(bytes, cursor::MoveTo(x as u16, y as u16), cursor::Show)?;
        }
        queue!(bytes, terminal::EndSynchronizedUpdate)?;
        Ok(bytes)
    }

    fn paint(&self, before: Option<&Self>) -> io::Result<()> {
        let mut out = io::stderr().lock();
        out.write_all(&self.delta(before)?)?;
        out.flush()
    }
}

/// The conversation as it stands above the input.
struct Behind {
    rows: Vec<String>,
    /// The panel right of it, which a dialog leaves in place.
    side: Option<super::panel::Side>,
    size: (u16, u16),
}

impl Behind {
    fn new(view: &Shared, size: (u16, u16), color: bool) -> Self {
        let (block, side) = Line(view.clone(), color).parts(size);
        Self {
            rows: block.lines().map(str::to_owned).collect(),
            side,
            size,
        }
    }

    /// The part of the screen a dialog may use.
    fn room(&self) -> (u16, u16) {
        let main = self.side.as_ref().map(|side| side.main as u16);
        (main.unwrap_or(self.size.0), self.size.1)
    }

    /// `frame`, drawn in that part, with the panel beside it.
    fn with_side(&self, mut frame: Frame) -> Frame {
        frame.size = self.size;
        if let Some(side) = &self.side {
            side.beside(&mut frame.rows);
        }
        frame
    }
}

/// The end of a text that is longer than its field, where the cursor is.
fn tail(text: &str, room: usize) -> &str {
    let mut from = text.len();
    let mut used = 0;
    for (at, g) in text.grapheme_indices(true).rev() {
        used += g.width();
        if used > room {
            break;
        }
        from = at;
    }
    &text[from..]
}

fn erase_last(text: &mut String) {
    if let Some((at, _)) = text.grapheme_indices(true).next_back() {
        text.truncate(at);
    }
}

fn add_text(text: &mut String, more: &str) {
    for ch in more.trim_matches(['\r', '\n']).chars() {
        if !ch.is_control() && text.len() + ch.len_utf8() <= MAX_TEXT {
            text.push(ch);
        }
    }
}

/// What a paste chord holds where the console sends the chord itself.
fn pasted(event: &TermEvent) -> Option<String> {
    match event {
        TermEvent::Paste(text) => Some(text.clone()),
        #[cfg(windows)]
        TermEvent::Key(key)
            if key.kind == KeyEventKind::Press
                && matches!(
                    (key.code, key.modifiers),
                    (
                        KeyCode::Char('v'),
                        KeyModifiers::ALT | KeyModifiers::CONTROL
                    ) | (KeyCode::Insert, KeyModifiers::SHIFT)
                ) =>
        {
            super::windows_clipboard::text()
        }
        _ => None,
    }
}

/// The character a key types, if it types one.
fn typed(key: &term::KeyEvent) -> Option<char> {
    // AltGr arrives as Ctrl+Alt on Windows.
    let plain = (key.modifiers - KeyModifiers::SHIFT).is_empty()
        || key
            .modifiers
            .contains(KeyModifiers::CONTROL | KeyModifiers::ALT);
    match key.code {
        KeyCode::Char(ch) if plain && !ch.is_control() => Some(ch),
        _ => None,
    }
}

fn leaves(key: &term::KeyEvent) -> bool {
    key.code == KeyCode::Esc
        || (key.modifiers == KeyModifiers::CONTROL && matches!(key.code, KeyCode::Char('c' | 'd')))
}

/// Where the list was drawn: the row of the screen with its first entry, and
/// how many are in view.
#[derive(Clone, Copy, Default)]
struct Drawn {
    top: usize,
    entries: usize,
}

struct Picker<'a> {
    list: List<'a>,
    matches: Vec<usize>,
    /// Counts past `matches` for the typed text itself.
    selected: usize,
    start: usize,
    query: String,
}

enum Action {
    Idle,
    Paint,
    Close,
    Take(Choice),
}

impl<'a> Picker<'a> {
    fn new(list: List<'a>) -> Self {
        let selected = list.selected.min(list.entries.len().saturating_sub(1));
        Self {
            matches: (0..list.entries.len()).collect(),
            selected,
            start: 0,
            query: String::new(),
            list,
        }
    }

    /// The typed text, where it may be taken and is no entry's name.
    fn other(&self) -> Option<(&str, &str)> {
        let query = self.query.trim();
        let known = self.list.entries.iter().any(|e| e.name == query);
        self.list
            .other
            .filter(|_| !query.is_empty() && !known)
            .map(|about| (query, about))
    }

    fn count(&self) -> usize {
        self.matches.len() + usize::from(self.other().is_some())
    }

    fn filter(&mut self) {
        let words: Vec<String> = self
            .query
            .to_lowercase()
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        self.matches = (0..self.list.entries.len())
            .filter(|&i| self.list.entries[i].matches(&words))
            .collect();
        self.selected = 0;
        self.start = 0;
    }

    fn step(&mut self, by: isize) -> Action {
        let old = self.selected;
        self.selected = self
            .selected
            .saturating_add_signed(by)
            .min(self.count().saturating_sub(1));
        if old == self.selected {
            Action::Idle
        } else {
            Action::Paint
        }
    }

    fn take(&self) -> Action {
        match self.matches.get(self.selected) {
            Some(&i) if self.list.entries[i].enabled => Action::Take(Choice::Entry(i)),
            Some(_) => Action::Idle,
            None => self.other().map_or(Action::Idle, |(name, _)| {
                Action::Take(Choice::Typed(name.to_owned()))
            }),
        }
    }

    fn key(&mut self, key: &term::KeyEvent, page: usize) -> Action {
        if leaves(key) {
            return Action::Close;
        }
        let page = page.saturating_sub(1).max(1) as isize;
        match key.code {
            KeyCode::Up => self.step(-1),
            KeyCode::Down => self.step(1),
            KeyCode::PageUp => self.step(-page),
            KeyCode::PageDown => self.step(page),
            KeyCode::Home => self.step(isize::MIN),
            KeyCode::End => self.step(isize::MAX),
            // Holding Enter down must not run through what opens next.
            KeyCode::Enter | KeyCode::Tab if key.kind == KeyEventKind::Press => self.take(),
            KeyCode::Backspace if !self.query.is_empty() => {
                erase_last(&mut self.query);
                self.filter();
                Action::Paint
            }
            KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => {
                self.query.clear();
                self.filter();
                Action::Paint
            }
            _ => match typed(key) {
                Some(ch) => {
                    add_text(&mut self.query, ch.encode_utf8(&mut [0; 4]));
                    self.filter();
                    Action::Paint
                }
                None => Action::Idle,
            },
        }
    }

    fn event(&mut self, event: &TermEvent, drawn: Drawn) -> Action {
        if let Some(text) = pasted(event) {
            add_text(&mut self.query, &text);
            self.filter();
            return Action::Paint;
        }
        match event {
            TermEvent::Key(key) if key.kind != KeyEventKind::Release => {
                self.key(key, drawn.entries)
            }
            TermEvent::Mouse(mouse) => match mouse.kind {
                MouseEventKind::ScrollDown => self.step(1),
                MouseEventKind::ScrollUp => self.step(-1),
                MouseEventKind::Down(MouseButton::Left) => {
                    match usize::from(mouse.row).checked_sub(drawn.top) {
                        Some(row) if row < drawn.entries && self.start + row < self.count() => {
                            self.selected = self.start + row;
                            self.take()
                        }
                        _ => Action::Idle,
                    }
                }
                _ => Action::Idle,
            },
            TermEvent::Resize(..) => Action::Paint,
            _ => Action::Idle,
        }
    }

    /// The entries in view, `rows` of them, in a box that stays as wide as the
    /// widest entry there is.
    fn boxed(&mut self, rows: usize, columns: usize, p: &Paint) -> Vec<String> {
        let count = self.count();
        let rows = rows.min(count);
        // The mark moves through the rows in view before the rows move.
        if rows > 0 {
            let lowest = (self.selected + 1).saturating_sub(rows);
            self.start = self
                .start
                .min(count - rows)
                .clamp(lowest, self.selected.max(lowest));
        }
        let all = &self.list.entries;
        let widest = |of: fn(&Entry) -> &str| all.iter().map(|e| of(e).width()).max().unwrap_or(0);
        let gap = |cells: usize| if cells > 0 { cells + 3 } else { 0 };
        let room = frame::room(columns).max(1);
        let states = widest(|e| &e.state);
        let states = if room >= gap(states) + 14 { states } else { 0 };
        let free = room.saturating_sub(2 + gap(states)).max(1);
        let (mut names, mut notes) = (widest(|e| &e.name), widest(|e| &e.note));
        if names + gap(notes) > free {
            if names + 3 + 10 > free && notes > 0 && free >= 40 {
                names = names.min(free / 2);
            }
            notes = notes.min(free.saturating_sub(names + 3));
            if notes < 8 {
                notes = 0;
            }
            names = names.min(free);
        }
        let typed = self.other();
        let mut drawn = Vec::new();
        for at in self.start..self.start + rows {
            let chosen = at == self.selected;
            let made;
            let entry = match self.matches.get(at) {
                Some(&i) => &all[i],
                None => {
                    let (name, about) = typed.unwrap_or_default();
                    made = Entry::new(name, about);
                    &made
                }
            };
            // The typed text has no column to keep to.
            let names = if at < self.matches.len() {
                names
            } else {
                entry.name.width().max(names).min(free)
            };
            let name = theme::fit(&entry.name, names);
            let mut text = if chosen {
                format!("{} {}", theme::strong(p, theme::SAGE, "❯"), p.bold(&name))
            } else {
                let tone = if entry.enabled {
                    theme::SAGE
                } else {
                    theme::MUTED
                };
                format!("  {}", theme::tint(p, tone, &name))
            };
            let mut used = 2 + name.width();
            let notes = notes.max(if at < self.matches.len() {
                0
            } else {
                free.saturating_sub(names + 3)
            });
            if notes > 0 && !entry.note.is_empty() {
                let note = theme::fit(&entry.note, notes);
                text.push_str(&" ".repeat(2 + names + 3 - used));
                let tone = match entry.note_tone {
                    tone if chosen && tone == theme::MUTED => theme::BODY,
                    tone => tone,
                };
                text.push_str(&theme::tint(p, tone, &note));
                used = 2 + names + 3 + note.width();
            }
            if states > 0 && !entry.state.is_empty() {
                let column = 2 + names + gap(notes) + 3;
                text.push_str(&" ".repeat(column.saturating_sub(used).max(1)));
                let pad = " ".repeat(states - entry.state.width());
                text.push_str(&pad);
                text.push_str(&theme::tint(p, entry.state_tone, &entry.state));
            }
            drawn.push(Row { text, chosen });
        }
        let inside = 2 + names + gap(notes) + gap(states);
        if drawn.is_empty() {
            drawn.push(Row::new(theme::tint(p, theme::MUTED, "nothing matches")));
        }
        let place = if count > rows {
            format!("{} of {count}", self.selected + 1)
        } else {
            String::new()
        };
        frame::boxed(
            self.list.title,
            &place,
            &drawn,
            Some(inside.min(room)),
            theme::LINE,
            columns,
            p,
        )
    }

    /// Under the input while the screen has free rows there, else over the end
    /// of the conversation, as the list of commands does it.
    fn screen(&mut self, above: &[String], size: (u16, u16), p: &Paint) -> (Frame, Drawn) {
        let columns = usize::from(size.0).max(1);
        let lines = usize::from(size.1);
        let border = if frame::fits(columns) { 1 } else { 0 };
        let wanted = self.list.entries.len().clamp(1, LIST_ROWS);
        let under = lines.saturating_sub(above.len() + 2 + 2 * border);
        let over = above.len().saturating_sub(2 + 2 * border);
        let below = under >= wanted || under >= over;
        let rows = wanted.min(if below { under } else { over }).max(1);
        let list = self.boxed(rows, columns, p);

        let mark = super::prompt_mark(columns, p.on);
        let start = markdown::clean(&mark).width();
        let mark = if p.on {
            format!("\x1b[{}m{mark}\x1b[0m", theme::SAGE.fg())
        } else {
            mark
        };
        let room = columns.saturating_sub(start + 1);
        let query = tail(&self.query, room.saturating_sub(1));
        let text = if query.is_empty() {
            theme::tint(p, theme::DIM, &theme::fit("Type to search", room))
        } else {
            query.to_owned()
        };
        let room = columns.saturating_sub(theme::margin(columns) + 3);
        let hints = |enter: &str| {
            let keys = [("↑↓", "browse"), ("Enter", enter), ("Esc", "close")];
            hint_keys::fit(&keys, room, p.on)
        };
        let mut keys = hints(self.list.enter);
        if !keys.contains("browse") {
            // The short word for what Enter does may leave room for all three.
            keys = hints(self.list.enter.split(',').next().unwrap_or_default());
        }
        let mut out = above.to_vec();
        let top;
        if below {
            top = out.len() + 1;
            out.push(format!("{mark}{text}"));
            out.extend(list);
            out.push(format!("{}  {keys}", theme::indent(columns)));
        } else {
            // A blank row stays between the list and the input.
            let end = out.len() - 1;
            top = end.saturating_sub(list.len());
            for (row, line) in out[top..end].iter_mut().zip(list) {
                *row = line;
            }
            if top > 0 {
                out[top - 1].clear();
            }
            out.push(format!("{mark}{text}"));
            out.push(String::new());
            out.push(format!("{}{keys}", theme::indent(columns)));
        }
        let input = if below { above.len() } else { out.len() - 3 };
        let drawn = Drawn {
            top: top + border,
            entries: rows,
        };
        let cursor = Some((start + query.width(), input));
        (Frame::new(size, out, cursor), drawn)
    }
}

/// Blocks until something happens, then takes along what is already waiting:
/// a paste can arrive as a burst of keys.
fn next_events() -> io::Result<Vec<TermEvent>> {
    let mut events = vec![term::read()?];
    while events.len() < 512 && term::poll(Duration::ZERO)? {
        events.push(term::read()?);
    }
    Ok(events)
}

/// Shows the list until an entry is taken or the list is closed.
pub(super) fn pick(list: List<'_>, view: &Shared, color: bool) -> io::Result<Option<Choice>> {
    if list.entries.is_empty() {
        return Ok(None);
    }
    let _raw = Raw::enter()?;
    let p = Paint { on: color };
    let mut picker = Picker::new(list);
    let mut size = super::terminal_dimensions();
    let mut above = Behind::new(view, size, color);
    let mut shown: Option<Frame> = None;
    let result = 'open: loop {
        let now = super::terminal_dimensions();
        if now != size {
            size = now;
            above = Behind::new(view, size, color);
        }
        let (next, drawn) = picker.screen(&above.rows, above.room(), &p);
        let next = above.with_side(next);
        next.paint(shown.as_ref())?;
        shown = Some(next);
        let mut changed = false;
        while !changed {
            for event in next_events()? {
                match picker.event(&event, drawn) {
                    Action::Idle => {}
                    Action::Paint => changed = true,
                    Action::Close => break 'open None,
                    Action::Take(choice) => break 'open Some(choice),
                }
            }
        }
    };
    let bare = Frame::new(above.room(), above.rows.clone(), None);
    above.with_side(bare).paint(shown.as_ref())?;
    Ok(result)
}

pub(super) struct Field<'a> {
    pub label: &'a str,
    pub text: String,
    /// Shown as dots.
    pub secret: bool,
    /// Shown while the field is empty.
    pub hint: &'a str,
    pub optional: bool,
}

impl<'a> Field<'a> {
    pub fn new(label: &'a str, hint: &'a str) -> Self {
        Self {
            label,
            text: String::new(),
            secret: false,
            hint,
            optional: false,
        }
    }
}

struct Form<'a> {
    title: &'a str,
    fields: Vec<Field<'a>>,
    note: &'a str,
    at: usize,
}

impl Form<'_> {
    fn screen(&self, above: &[String], size: (u16, u16), p: &Paint) -> Frame {
        let columns = usize::from(size.0).max(1);
        let lines = usize::from(size.1);
        let room = frame::room(columns).clamp(1, 60);
        let labels = self
            .fields
            .iter()
            .map(|f| f.label.width() + 2)
            .max()
            .unwrap_or(0)
            .min(room / 2);
        let free = room.saturating_sub(labels + 1).max(1);
        let mut rows = Vec::new();
        let mut cursor = (0, 0);
        for (i, field) in self.fields.iter().enumerate() {
            let dots;
            let text = if field.secret {
                dots = "•".repeat(field.text.chars().count());
                &dots
            } else {
                &field.text
            };
            let shown = tail(text, free);
            if i == self.at {
                cursor = (labels + shown.width(), i);
            }
            let label = theme::fit(field.label, labels.saturating_sub(1));
            let label = theme::tint(p, theme::MUTED, &format!("{label:<labels$}"));
            let value = if shown.is_empty() {
                theme::tint(p, theme::DIM, &theme::fit(field.hint, free))
            } else {
                theme::tint(p, theme::BODY, shown)
            };
            rows.push(Row::new(format!("{label}{value}")));
        }
        if !self.note.is_empty() {
            rows.push(Row::new(String::new()));
            rows.extend(
                markdown::literal(self.note, room)
                    .iter()
                    .map(|row| Row::new(theme::tint(p, theme::DIM, row))),
            );
        }
        let inside = frame::fits(columns).then_some(room);
        let drawn = frame::boxed(self.title, "", &rows, inside, theme::LINE, columns, p);
        let last = self.at + 1 == self.fields.len();
        let keys = hint_keys::fit(
            &[
                ("Enter", if last { "save" } else { "next" }),
                ("Esc", "cancel"),
            ],
            columns.saturating_sub(theme::margin(columns) + 3),
            p.on,
        );
        let border = usize::from(frame::fits(columns));
        let titled = if border == 1 {
            1
        } else {
            usize::from(!self.title.is_empty())
        };
        // The form stays whole: the conversation gives way to it.
        let keep = lines.saturating_sub(drawn.len() + 1).min(above.len());
        let mut out = above[above.len() - keep..].to_vec();
        let cursor = (
            theme::margin(columns) + 2 * border + cursor.0,
            keep + titled + cursor.1,
        );
        out.extend(drawn);
        out.push(format!("{}  {keys}", theme::indent(columns)));
        Frame::new(size, out, Some(cursor))
    }

    fn event(&mut self, event: &TermEvent) -> Option<bool> {
        let at = self.at;
        if let Some(text) = pasted(event) {
            add_text(&mut self.fields[at].text, &text);
            return None;
        }
        let TermEvent::Key(key) = event else {
            return None;
        };
        if key.kind == KeyEventKind::Release {
            return None;
        }
        if leaves(key) {
            return Some(false);
        }
        match key.code {
            KeyCode::Enter if key.kind == KeyEventKind::Press => {
                if self.fields[at].text.trim().is_empty() && !self.fields[at].optional {
                    return None;
                }
                if at + 1 == self.fields.len() {
                    return Some(true);
                }
                self.at += 1;
            }
            KeyCode::Down | KeyCode::Tab => self.at = (at + 1).min(self.fields.len() - 1),
            KeyCode::Up | KeyCode::BackTab => self.at = at.saturating_sub(1),
            KeyCode::Backspace => erase_last(&mut self.fields[at].text),
            KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => {
                self.fields[at].text.clear();
            }
            _ => {
                if let Some(ch) = typed(key) {
                    add_text(&mut self.fields[at].text, ch.encode_utf8(&mut [0; 4]));
                }
            }
        }
        None
    }

    fn missing(&self) -> Option<usize> {
        self.fields
            .iter()
            .position(|f| !f.optional && f.text.trim().is_empty())
    }
}

/// Asks for the fields in a box where the input was. None when cancelled.
pub(super) fn fill(
    title: &str,
    fields: Vec<Field<'_>>,
    note: &str,
    view: &Shared,
    color: bool,
) -> io::Result<Option<Vec<String>>> {
    let _raw = Raw::enter()?;
    let p = Paint { on: color };
    let at = fields
        .iter()
        .position(|f| f.text.is_empty())
        .unwrap_or_default();
    let mut form = Form {
        title,
        fields,
        note,
        at,
    };
    let mut size = super::terminal_dimensions();
    let mut above = Behind::new(view, size, color);
    let mut shown: Option<Frame> = None;
    let saved = 'open: loop {
        let now = super::terminal_dimensions();
        if now != size {
            size = now;
            above = Behind::new(view, size, color);
        }
        let next = above.with_side(form.screen(&above.rows, above.room(), &p));
        next.paint(shown.as_ref())?;
        shown = Some(next);
        for event in next_events()? {
            match form.event(&event) {
                // An earlier field may have been skipped with the arrows.
                Some(true) if let Some(at) = form.missing() => form.at = at,
                Some(saved) => break 'open saved,
                None => {}
            }
        }
    };
    let bare = Frame::new(above.room(), above.rows.clone(), None);
    above.with_side(bare).paint(shown.as_ref())?;
    Ok(saved.then(|| {
        form.fields
            .into_iter()
            .map(|f| f.text.trim().to_owned())
            .collect()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(count: usize, other: Option<&str>) -> List<'_> {
        List {
            title: "provider",
            enter: "use",
            entries: (0..count)
                .map(|i| {
                    let mut entry = Entry::new(
                        &format!("Entry {i} 日本語"),
                        "a-long/model-name-that-goes-on and 11 more",
                    )
                    .state(if i == 0 { "in use" } else { "no key" }, theme::DIM);
                    entry.enabled = i != 2;
                    entry
                })
                .collect(),
            selected: 0,
            other,
        }
    }

    fn press(code: KeyCode) -> TermEvent {
        TermEvent::Key(term::KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn clean(frame: &Frame) -> Vec<String> {
        frame.rows.iter().map(|row| markdown::clean(row)).collect()
    }

    #[test]
    fn a_list_fits_any_window_and_keeps_its_input_in_view() {
        for on in [false, true] {
            let p = Paint { on };
            for columns in 1..130u16 {
                for lines in [1, 2, 5, 9, 14, 24, 40] {
                    for conversation in [0, 6, 30] {
                        let above = vec!["text".to_owned(); conversation.min(usize::from(lines))];
                        let mut picker = Picker::new(list(12, None));
                        let (frame, _) = picker.screen(&above, (columns, lines), &p);
                        assert_eq!(frame.rows.len(), usize::from(lines));
                        let rows = clean(&frame);
                        assert!(
                            rows.iter().all(|r| r.width() < usize::from(columns).max(5)),
                            "{columns}x{lines}: {rows:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn the_mark_moves_through_the_rows_in_view_before_they_scroll() {
        let p = Paint { on: false };
        let above = vec![String::new(); 2];
        let mut picker = Picker::new(list(12, None));
        let (_, drawn) = picker.screen(&above, (100, 30), &p);
        assert_eq!(drawn.entries, LIST_ROWS);
        for _ in 0..LIST_ROWS - 1 {
            picker.event(&press(KeyCode::Down), drawn);
        }
        picker.screen(&above, (100, 30), &p);
        assert_eq!(picker.start, 0);
        picker.event(&press(KeyCode::Down), drawn);
        picker.screen(&above, (100, 30), &p);
        assert_eq!(picker.start, 1);
        picker.event(&press(KeyCode::Up), drawn);
        picker.screen(&above, (100, 30), &p);
        assert_eq!(picker.start, 1);
        // A click takes the entry under it.
        let click = TermEvent::Mouse(term::MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 9,
            row: drawn.top as u16 + 3,
            modifiers: KeyModifiers::NONE,
        });
        assert!(matches!(
            picker.event(&click, drawn),
            Action::Take(Choice::Entry(4))
        ));
    }

    #[test]
    fn typing_searches_and_enter_takes_only_what_can_be_taken() {
        let mut picker = Picker::new(list(12, Some("use this name")));
        let drawn = Drawn { top: 0, entries: 9 };
        let type_in = |picker: &mut Picker, text: &str| {
            for ch in text.chars() {
                picker.event(&press(KeyCode::Char(ch)), drawn);
            }
        };
        type_in(&mut picker, "ENTRY 2");
        assert_eq!(picker.matches, [2]);
        assert!(
            matches!(picker.event(&press(KeyCode::Enter), drawn), Action::Idle),
            "a disabled entry stays where it is"
        );
        picker.event(
            &TermEvent::Key(term::KeyEvent::new(
                KeyCode::Char('u'),
                KeyModifiers::CONTROL,
            )),
            drawn,
        );
        type_in(&mut picker, "my-model");
        assert!(picker.matches.is_empty());
        assert!(matches!(
            picker.event(&press(KeyCode::Enter), drawn),
            Action::Take(Choice::Typed(name)) if name == "my-model"
        ));
        assert!(matches!(
            picker.event(&press(KeyCode::Esc), drawn),
            Action::Close
        ));
        let held =
            term::KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Repeat);
        assert!(matches!(
            picker.event(&TermEvent::Key(held), drawn),
            Action::Idle
        ));
    }

    #[test]
    fn a_form_hides_secrets_and_keeps_the_cursor_in_its_field() {
        let mut key = Field::new("API key", "");
        key.secret = true;
        let mut form = Form {
            title: "DeepSeek",
            fields: vec![Field::new("address", "http://localhost:11434/v1"), key],
            note: "Saved on this computer. Only you can read it.",
            at: 0,
        };
        assert_eq!(form.event(&press(KeyCode::Enter)), None);
        assert_eq!(form.at, 0, "an empty field is not passed over");
        form.event(&TermEvent::Paste("http://x/v1\n".into()));
        form.event(&press(KeyCode::Enter));
        form.event(&TermEvent::Paste("sk-secret".into()));
        let p = Paint { on: true };
        for columns in 1..100u16 {
            for lines in [1, 4, 9, 30] {
                let above = vec!["text".to_owned(); usize::from(lines)];
                let frame = form.screen(&above, (columns, lines), &p);
                let rows = clean(&frame);
                assert!(rows.iter().all(|r| !r.contains("secret")));
                assert!(
                    rows.iter().all(|r| r.width() < usize::from(columns).max(5)),
                    "{columns}: {rows:?}"
                );
                if columns > 60 && lines > 9 {
                    let (x, y) = frame.cursor.unwrap();
                    let before: String = rows[y].chars().take(x).collect();
                    assert!(before.ends_with("•••"), "{rows:?} {x},{y}");
                }
            }
        }
        assert_eq!(form.event(&press(KeyCode::Enter)), Some(true));
        assert_eq!(form.event(&press(KeyCode::Esc)), Some(false));
    }

    #[test]
    fn only_changed_rows_are_written() {
        let a = Frame::new((40, 3), vec!["one".into(), "two".into()], Some((2, 1)));
        let b = Frame::new((40, 3), vec!["one".into(), "2".into()], Some((2, 1)));
        assert!(a.delta(Some(&a)).unwrap().is_empty());
        let bytes = String::from_utf8(b.delta(Some(&a)).unwrap()).unwrap();
        assert!(bytes.contains('2') && !bytes.contains("one") && !bytes.contains("\x1b[2J"));
    }
}
