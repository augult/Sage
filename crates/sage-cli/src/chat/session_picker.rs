use super::*;
use crossterm::event::{MouseButton, MouseEventKind};
use crossterm::{cursor, queue};
use std::io::{self, Write};
use unicode_segmentation::UnicodeSegmentation;

const BG: &str = "48;5;234";
const EDGE: &str = "48;5;234;38;5;239";
const PRIMARY: &str = "48;5;234;38;5;253";
const MUTED: &str = "48;5;234;38;5;247";
const GREEN: &str = "48;5;234;38;5;151;1";
const FOCUS: &str = "48;5;236;38;5;253;1";
const FOCUS_GREEN: &str = "48;5;236;38;5;151;1";
const FOCUS_MUTED: &str = "48;5;236;38;5;249";
const DIM: &str = "48;5;232;38;5;240";

fn activity_order(a: &SessionMeta, b: &SessionMeta) -> std::cmp::Ordering {
    a.updated
        .cmp(&b.updated)
        .then_with(|| a.created.cmp(&b.created))
        .then_with(|| a.id.cmp(&b.id))
}

pub(super) fn latest_in_folder<'a>(all: &'a [SessionMeta], cwd: &Path) -> Option<&'a SessionMeta> {
    all.iter()
        .filter(|m| m.why_closed.is_none() && Path::new(&m.cwd) == cwd)
        .max_by(|a, b| activity_order(a, b))
}

struct Raw;
impl Drop for Raw {
    fn drop(&mut self) {
        let _ = terminal::disable_raw_mode();
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Frame {
    size: (u16, u16),
    rows: Vec<String>,
}
impl Frame {
    fn delta(&self, before: Option<&Self>) -> io::Result<Vec<u8>> {
        if before == Some(self) {
            return Ok(Vec::new());
        }
        let mut bytes = Vec::new();
        queue!(bytes, terminal::BeginSynchronizedUpdate)?;
        if before.is_none() {
            queue!(bytes, cursor::Hide)?;
        }
        let old = before.filter(|old| old.size == self.size);
        for (i, row) in self.rows.iter().enumerate() {
            if old.and_then(|old| old.rows.get(i)) == Some(row) {
                continue;
            }
            queue!(bytes, cursor::MoveTo(0, i as u16))?;
            write!(bytes, "{row}")?;
            queue!(bytes, terminal::Clear(terminal::ClearType::UntilNewLine))?;
        }
        queue!(bytes, terminal::EndSynchronizedUpdate)?;
        Ok(bytes)
    }
}
fn paint_frame(frame: &Frame, before: Option<&Frame>) -> io::Result<()> {
    let bytes = frame.delta(before)?;
    if bytes.is_empty() {
        return Ok(());
    }
    let mut out = io::stderr().lock();
    out.write_all(&bytes)?;
    out.flush()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum DateGroup {
    Today,
    Yesterday,
    Week,
    Month,
    Older,
}
impl DateGroup {
    fn from_age(age: i64) -> Self {
        match age {
            ..=0 => Self::Today,
            1 => Self::Yesterday,
            2..=7 => Self::Week,
            8..=30 => Self::Month,
            _ => Self::Older,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Today => "Today",
            Self::Yesterday => "Yesterday",
            Self::Week => "Last 7 days",
            Self::Month => "Last 30 days",
            Self::Older => "Older",
        }
    }
}

#[derive(Clone, Copy)]
enum Row {
    Group(DateGroup),
    Session(usize),
}
struct Item<'a> {
    meta: &'a SessionMeta,
    title: String,
    search: String,
    group: DateGroup,
    date: String,
}
#[derive(Clone, Copy)]
struct Calendar {
    year: i64,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
}
impl Calendar {
    fn number(self) -> i64 {
        // Gregorian day ordinal. Compare date fields instead of 24-hour durations (DST).
        let y = self.year - i64::from(self.month <= 2);
        let yoe = y.rem_euclid(400);
        let mp = if self.month > 2 {
            self.month - 3
        } else {
            self.month + 9
        };
        y.div_euclid(400) * 146_097 + 365 * yoe + yoe / 4 - yoe / 100
            + i64::from((153 * mp + 2) / 5 + self.day - 1)
    }
    fn utc(stamp: u64) -> Self {
        let s = stamp / 1_000;
        let (year, month, day) = sage_core::util::civil_date(s);
        Self {
            year,
            month,
            day,
            hour: ((s / 3_600) % 24) as u32,
            minute: ((s / 60) % 60) as u32,
        }
    }
}

#[cfg(windows)]
fn calendar(stamp: u64) -> Option<Calendar> {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::System::Time::{
        FileTimeToSystemTime, SystemTimeToTzSpecificLocalTimeEx,
    };
    // FILETIME counts 100ns since 1601; Unix milliseconds start in 1970.
    let ticks = stamp
        .checked_mul(10_000)?
        .checked_add(116_444_736_000_000_000)?;
    let input = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    // SAFETY: all buffers are initialized and owned here. A null zone selects the OS local zone.
    if unsafe { FileTimeToSystemTime(&input, &mut utc) } == 0
        || unsafe { SystemTimeToTzSpecificLocalTimeEx(std::ptr::null(), &utc, &mut local) } == 0
    {
        return None;
    }
    Some(Calendar {
        year: local.wYear.into(),
        month: local.wMonth.into(),
        day: local.wDay.into(),
        hour: local.wHour.into(),
        minute: local.wMinute.into(),
    })
}
#[cfg(unix)]
fn calendar(stamp: u64) -> Option<Calendar> {
    let second = libc::time_t::try_from(stamp / 1_000).ok()?;
    let mut time = std::mem::MaybeUninit::<libc::tm>::uninit();
    // SAFETY: localtime_r writes into our own buffer and returns null on overflow.
    if unsafe { libc::localtime_r(&second, time.as_mut_ptr()) }.is_null() {
        return None;
    }
    let time = unsafe { time.assume_init() };
    Some(Calendar {
        year: i64::from(time.tm_year) + 1900,
        month: (time.tm_mon + 1) as u32,
        day: time.tm_mday as u32,
        hour: time.tm_hour as u32,
        minute: time.tm_min as u32,
    })
}
#[cfg(not(any(windows, unix)))]
fn calendar(_stamp: u64) -> Option<Calendar> {
    None
}

fn date_info(stamp: u64, today: i64) -> (DateGroup, String) {
    let date = calendar(stamp).unwrap_or_else(|| Calendar::utc(stamp));
    let group = DateGroup::from_age(today - date.number());
    let label = if matches!(group, DateGroup::Today | DateGroup::Yesterday) {
        format!("{:02}:{:02}", date.hour, date.minute)
    } else {
        format!("{:02}/{:02}/{:04}", date.day, date.month, date.year)
    };
    (group, label)
}

struct Picker<'a> {
    items: Vec<Item<'a>>,
    current: Option<&'a str>,
    matches: Vec<usize>,
    rows: Vec<Row>,
    selected: usize,
    top: usize,
    search_open: bool,
    query: String,
}
impl<'a> Picker<'a> {
    fn new(all: &'a [SessionMeta], current: Option<&'a str>, today: i64) -> Self {
        let mut items: Vec<_> = all
            .iter()
            .map(|meta| {
                let title = listing::inline(&meta.title);
                let title = if title.trim().is_empty() {
                    "Untitled session".into()
                } else {
                    title
                };
                let (group, date) = date_info(meta.updated, today);
                let search = format!(
                    "{} {}",
                    title.to_lowercase(),
                    listing::inline(&meta.cwd).to_lowercase()
                );
                Item {
                    meta,
                    title,
                    search,
                    group,
                    date,
                }
            })
            .collect();
        items.sort_by(|a, b| activity_order(b.meta, a.meta));
        let mut p = Self {
            items,
            current,
            matches: Vec::new(),
            rows: Vec::new(),
            selected: 0,
            top: 0,
            search_open: false,
            query: String::new(),
        };
        p.filter();
        p
    }
    fn selected_item(&self) -> Option<usize> {
        self.matches.get(self.selected).copied()
    }
    fn filter(&mut self) {
        let selected = self.selected_item();
        let lower = self.query.to_lowercase();
        let terms: Vec<_> = lower.split_whitespace().collect();
        self.matches = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(i, item)| {
                terms
                    .iter()
                    .all(|word| item.search.contains(word))
                    .then_some(i)
            })
            .collect();
        self.selected = selected
            .and_then(|i| self.matches.iter().position(|&n| n == i))
            .unwrap_or(0);
        self.rows.clear();
        let mut group = None;
        for (j, &i) in self.matches.iter().enumerate() {
            let next = self.items[i].group;
            if group != Some(next) {
                self.rows.push(Row::Group(next));
                group = Some(next);
            }
            self.rows.push(Row::Session(j));
        }
        self.top = 0;
    }
    fn resume_id(&self) -> Option<String> {
        let item = &self.items[self.selected_item()?];
        (self.current != Some(item.meta.id.as_str())
            && item.meta.status != SessionStatus::Running
            && item.meta.why_closed.is_none())
        .then(|| item.meta.id.clone())
    }
    /// Keep the selected session in view; prefer keeping its heading too when there is room.
    fn keep_visible(&mut self, slots: usize) {
        if slots == 0 {
            return;
        }
        if let Some(i) = self
            .rows
            .iter()
            .position(|r| matches!(*r, Row::Session(j) if j==self.selected))
        {
            if i < self.top {
                self.top = i;
            }
            if i >= self.top + slots {
                self.top = i + 1 - slots;
            }
            if self.top == i && i > 0 && slots > 1 && matches!(self.rows[i - 1], Row::Group(_)) {
                self.top = i - 1;
            }
        }
        self.top = self.top.min(self.rows.len().saturating_sub(slots));
    }
    fn step(&mut self, by: isize) -> Action {
        let old = self.selected;
        self.selected = self
            .selected
            .saturating_add_signed(by)
            .min(self.matches.len().saturating_sub(1));
        if old == self.selected {
            Action::Idle
        } else {
            Action::Paint
        }
    }
    fn key(&mut self, k: term::KeyEvent, slots: usize) -> Action {
        use Action::*;
        let control = k.modifiers.contains(KeyModifiers::CONTROL);
        let text = k.modifiers.is_empty() || k.modifiers == KeyModifiers::SHIFT;
        if k.code == KeyCode::Esc || (control && matches!(k.code, KeyCode::Char('c' | 'd'))) {
            return Close;
        }
        if self.search_open {
            match k.code {
                KeyCode::Enter | KeyCode::Tab if k.kind == KeyEventKind::Press => {
                    self.search_open = false;
                    return Paint;
                }
                KeyCode::Char(ch)
                    if text && !ch.is_control() && self.query.len() + ch.len_utf8() <= 180 =>
                {
                    self.query.push(ch);
                    self.filter();
                    return Paint;
                }
                KeyCode::Backspace => {
                    if let Some((at, _)) = self.query.grapheme_indices(true).next_back() {
                        self.query.truncate(at);
                        self.filter();
                        return Paint;
                    }
                }
                _ => {}
            }
        }
        match k.code {
            KeyCode::Char('/') if !self.search_open && text => {
                self.search_open = true;
                Paint
            }
            KeyCode::Up => self.step(-1),
            KeyCode::Down => self.step(1),
            KeyCode::PageUp => self.step(-(slots.max(1) as isize - 1).max(1)),
            KeyCode::PageDown => self.step((slots.max(1) as isize - 1).max(1)),
            KeyCode::Home if !self.search_open => self.step(isize::MIN),
            KeyCode::End if !self.search_open => self.step(isize::MAX),
            KeyCode::Enter if !self.search_open && k.kind == KeyEventKind::Press => {
                self.resume_id().map_or(Idle, Resume)
            }
            _ => Idle,
        }
    }
    fn mouse(&mut self, event: term::MouseEvent, l: Layout) -> Action {
        let x = usize::from(event.column);
        let y = usize::from(event.row);
        if !(l.x..l.x + l.width).contains(&x) || !(l.y..l.y + l.height).contains(&y) {
            return Action::Idle;
        }
        match event.kind {
            MouseEventKind::ScrollDown => self.step(3),
            MouseEventKind::ScrollUp => self.step(-3),
            MouseEventKind::Down(MouseButton::Left) if y == l.header && x >= l.x + l.width / 2 => {
                self.search_open = true;
                Action::Paint
            }
            MouseEventKind::Down(MouseButton::Left) if (l.body..l.body + l.slots).contains(&y) => {
                if let Some(&Row::Session(j)) = self.rows.get(self.top + y - l.body)
                    && j != self.selected
                {
                    self.selected = j;
                    return Action::Paint;
                }
                Action::Idle
            }
            _ => Action::Idle,
        }
    }
}
enum Action {
    Idle,
    Paint,
    Close,
    Resume(String),
}

#[derive(Clone, Copy)]
struct Layout {
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    header: usize,
    body: usize,
    slots: usize,
    footer: Option<usize>,
    margin: bool,
    rules: bool,
}
impl Layout {
    fn new(size: (u16, u16), entries: usize) -> Self {
        let cols = usize::from(size.0);
        let rows = usize::from(size.1);
        let width = cols.saturating_sub(if cols >= 16 { 3 } else { 1 }).min(61);
        let max_h = rows.saturating_sub(if rows >= 9 { 2 } else { 0 });
        let height = (entries.saturating_add(6).clamp(7, 18)).min(max_h);
        let x = cols.saturating_sub(width) / 2;
        let y = rows.saturating_sub(height) / 2;
        let margin = width >= 15 && height >= 6;
        let rules = margin && width >= 24 && height >= 10;
        let header = y + usize::from(margin);
        let body = header + 1 + usize::from(rules);
        let footer = (height >= 3).then(|| y + height - 1 - usize::from(margin));
        let end = footer.map_or(y + height, |f| f.saturating_sub(usize::from(rules)));
        Self {
            x,
            y,
            width,
            height,
            header,
            body,
            slots: end.saturating_sub(body),
            footer,
            margin,
            rules,
        }
    }
    fn inside(self) -> usize {
        self.width.saturating_sub(usize::from(self.margin) * 2)
    }
}
fn padded(s: &str, width: usize) -> String {
    let s = markdown::clip(s, width);
    format!("{}{}", s, " ".repeat(width - s.width()))
}
fn cap(key: &str) -> String {
    format!("\x1b[48;5;237;38;5;253m {key} \x1b[0m")
}
fn plain_clip(s: &str, width: usize) -> String {
    if s.width() <= width {
        return s.to_owned();
    }
    if width == 0 {
        return String::new();
    }
    format!("{}…", markdown::clip(s, width - 1).trim_end())
}
fn sgr(style: &str, text: &str) -> String {
    format!("\x1b[{style}m{text}\x1b[0m")
}
fn inside(l: Layout, text: String) -> String {
    if l.margin {
        format!("{}{text}{}", sgr(BG, " "), sgr(BG, " "))
    } else {
        text
    }
}

fn card(p: &mut Picker<'_>, l: Layout) -> Vec<String> {
    let w = l.inside();
    // The full first and last rows stay filled; there is no outline.
    let mut out = vec![sgr(BG, &" ".repeat(l.width)); l.height];
    if l.width == 0 || l.height == 0 {
        return out;
    }
    let inset = if w >= 6 { 2 } else { 0 };
    let content = w.saturating_sub(inset * 2);
    let title = markdown::clip("Sessions", content);
    let header = if w >= 25 && (p.search_open || !p.query.is_empty()) {
        let status = if p.search_open { "│" } else { "" };
        let query = plain_clip(&p.query, content.saturating_sub(12));
        let q = format!("/ {query}{status}");
        let used = inset + title.width() + q.width();
        format!(
            "{}{}{}{}",
            sgr(BG, &" ".repeat(inset)),
            sgr(GREEN, title),
            sgr(BG, &" ".repeat(w.saturating_sub(used + inset))),
            sgr(MUTED, &format!("{q}{}", " ".repeat(inset)))
        )
    } else if w >= 25 {
        let search = "/ Search";
        format!(
            "{}{}{}{}",
            sgr(BG, &" ".repeat(inset)),
            sgr(GREEN, title),
            sgr(
                BG,
                &" ".repeat(w - inset * 2 - title.width() - search.width())
            ),
            sgr(MUTED, &format!("{search}{}", " ".repeat(inset)))
        )
    } else if p.search_open {
        sgr(MUTED, &padded(&format!("/ {}│", p.query), w))
    } else {
        sgr(GREEN, &padded(&format!("{}{title}", " ".repeat(inset)), w))
    };
    out[l.header - l.y] = inside(l, header);
    let rule = || {
        inside(
            l,
            sgr(EDGE, &format!(" {} ", "─".repeat(w.saturating_sub(2)))),
        )
    };
    if l.rules {
        out[l.header + 1 - l.y] = rule();
    }
    p.keep_visible(l.slots);
    let mut last = 0;
    for offset in 0..l.slots {
        let position = l.body + offset - l.y;
        let line = match p.rows.get(p.top + offset).copied() {
            Some(Row::Group(group)) => sgr(
                MUTED,
                &padded(
                    &format!("{}{name}", " ".repeat(inset), name = group.label()),
                    w,
                ),
            ),
            Some(Row::Session(i)) => {
                last = i + 1;
                let item = &p.items[p.matches[i]];
                let selected = p.selected == i;
                let marker = if selected { "›" } else { " " };
                let lead = padded(&format!("{}{marker} ", " ".repeat(inset)), w.min(inset + 2));
                let meta = if p.current == Some(item.meta.id.as_str()) {
                    "current"
                } else if item.meta.status == SessionStatus::Running {
                    "running"
                } else if item.meta.why_closed.is_some() {
                    "read-only"
                } else {
                    &item.date
                };
                let meta = if w >= 34 {
                    format!("  {meta}{}", " ".repeat(inset))
                } else {
                    String::new()
                };
                let room = w.saturating_sub(lead.width() + meta.width());
                let name = padded(&plain_clip(&item.title, room), room);
                let (mark, label, date) = if selected {
                    (FOCUS_GREEN, FOCUS, FOCUS_MUTED)
                } else {
                    (PRIMARY, PRIMARY, MUTED)
                };
                format!(
                    "{}{}{}",
                    sgr(mark, &lead),
                    sgr(label, &name),
                    sgr(date, &meta)
                )
            }
            None if offset == 0 && p.matches.is_empty() => {
                sgr(MUTED, &padded("  No matching sessions", w))
            }
            None => sgr(BG, &" ".repeat(w)),
        };
        out[position] = inside(l, line);
    }
    if let Some(f) = l.footer {
        if l.rules {
            out[f - l.y - 1] = rule();
        }
        let count = if last != 0 && w >= 54 {
            format!(
                "{}{} of {}",
                if last < p.matches.len() { "↓ " } else { "" },
                last,
                p.matches.len()
            )
        } else {
            String::new()
        };
        let keys: &[(&str, &str)] = if w >= 46 {
            &[("↑↓", "scroll"), ("Enter", "resume"), ("Esc", "close")]
        } else if w >= 20 {
            &[("↑↓", ""), ("Enter", ""), ("Esc", "")]
        } else {
            &[("Esc", "")]
        };
        let plain = keys
            .iter()
            .map(|(key, label)| key.width() + 3 + label.width())
            .sum::<usize>()
            + 2 * keys.len().saturating_sub(1);
        if inset + plain + count.width() + inset <= w {
            let mut line = sgr(BG, &" ".repeat(inset));
            for (i, (key, label)) in keys.iter().enumerate() {
                if i > 0 {
                    line.push_str(&sgr(BG, "  "));
                }
                line.push_str(&cap(key));
                line.push_str(&sgr(MUTED, &format!(" {label}")));
            }
            let pad = w - inset - plain - count.width() - inset;
            line.push_str(&sgr(
                MUTED,
                &format!("{}{count}{}", " ".repeat(pad), " ".repeat(inset)),
            ));
            out[f - l.y] = inside(l, line);
        } else {
            out[f - l.y] = inside(l, sgr(MUTED, &padded(" Esc", w)));
        }
    }
    out
}

/// Return only graphemes wholly inside this cell span. If one straddles the modal edge,
/// pad that cell instead of splitting it or sliding the rest of the text.
fn cells(text: &str, start: usize, end: usize) -> String {
    let mut x = 0;
    let mut out = String::new();
    for g in text.graphemes(true) {
        let next = x + g.width();
        if x >= end {
            break;
        }
        if next > start {
            if x >= start && next <= end {
                out.push_str(g);
            } else {
                out.push_str(&" ".repeat(end.min(next).saturating_sub(start.max(x))));
            }
        }
        x = next;
    }
    padded(&out, end.saturating_sub(start))
}
fn backdrop(view: &Shared, size: (u16, u16), color: bool) -> Frame {
    let left = Line(view.clone(), color).render_at(size);
    let mut footer = Footer {
        view: view.clone(),
        color,
    };
    let status = footer.status("", 0, size.0, color);
    let mut rows: Vec<_> = left.lines().map(str::to_owned).collect();
    let mark = super::prompt_mark(usize::from(size.0), color);
    rows.push(if color {
        sgr(&super::theme::SAGE.fg(), &mark)
    } else {
        mark
    });
    rows.extend(status.lines().map(str::to_owned));
    rows.resize(usize::from(size.1), String::new());
    Frame { size, rows }
}
fn overlay(base: &Frame, p: &mut Picker<'_>, l: Layout, color: bool) -> Frame {
    let width = usize::from(base.size.0.saturating_sub(1));
    let panel = card(p, l);
    let rows = base
        .rows
        .iter()
        .enumerate()
        .map(|(y, row)| {
            let text = markdown::clean(row);
            let dim = |s: String| if color { sgr(DIM, &s) } else { s };
            if l.width != 0 && (l.y..l.y + l.height).contains(&y) {
                let x2 = l.x + l.width;
                format!(
                    "{}{}{}",
                    dim(cells(&text, 0, l.x)),
                    if color {
                        panel[y - l.y].clone()
                    } else {
                        sgr("7", &markdown::clean(&panel[y - l.y]))
                    },
                    dim(cells(&text, x2, width))
                )
            } else {
                dim(cells(&text, 0, width))
            }
        })
        .collect();
    Frame {
        size: base.size,
        rows,
    }
}

pub(super) fn pick(
    all: &[SessionMeta],
    current: Option<&str>,
    view: &Shared,
    color: bool,
) -> io::Result<Option<String>> {
    if all.is_empty() {
        return Ok(None);
    }
    terminal::enable_raw_mode()?;
    let _raw = Raw;
    let now = sage_core::util::now_ms();
    let mut p = Picker::new(
        all,
        current,
        calendar(now).unwrap_or_else(|| Calendar::utc(now)).number(),
    );
    let mut saved = backdrop(view, terminal_dimensions(), color);
    let mut previous = None;
    let result = 'popup: loop {
        let size = terminal_dimensions();
        if size != saved.size {
            saved = backdrop(view, size, color);
        }
        let layout = Layout::new(size, p.rows.len());
        let next = overlay(&saved, &mut p, layout, color);
        paint_frame(&next, previous.as_ref())?;
        previous = Some(next);
        loop {
            let action = match term::read() {
                Ok(TermEvent::Key(key)) if key.kind != KeyEventKind::Release => {
                    p.key(key, layout.slots)
                }
                Ok(TermEvent::Mouse(event)) => p.mouse(event, layout),
                Ok(TermEvent::Resize(..)) => Action::Paint,
                Ok(_) => Action::Idle,
                Err(error) => break 'popup Err(error),
            };
            match action {
                Action::Idle => {}
                Action::Paint => break,
                Action::Close => break 'popup Ok(None),
                Action::Resume(id) => break 'popup Ok(Some(id)),
            }
        }
    };
    let size = terminal_dimensions();
    if size != saved.size {
        saved = backdrop(view, size, color);
    }
    paint_frame(&saved, previous.as_ref())?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    // A fixed date and relative offsets. Use the same zone as the production grouping.
    const STAMP: u64 = 1_798_000_000_000;
    fn today() -> i64 {
        calendar(STAMP)
            .unwrap_or_else(|| Calendar::utc(STAMP))
            .number()
    }
    fn item(n: usize, day: u64, title: &str, cwd: &str) -> SessionMeta {
        let ts = STAMP - day * 86_400_000;
        SessionMeta {
            id: format!("preview-{n}"),
            title: title.into(),
            title_pending: false,
            cwd: cwd.into(),
            provider: "custom".into(),
            model: "fixture".into(),
            mode: "sage".into(),
            effort: "auto".into(),
            simulated: false,
            created: ts - 60_000,
            updated: ts,
            status: SessionStatus::Resumable,
            outcome: None,
            verified: None,
            stats: Default::default(),
            skills: Vec::new(),
            goal: None,
            why_closed: None,
        }
    }
    fn key(k: KeyCode) -> term::KeyEvent {
        term::KeyEvent::new(k, KeyModifiers::NONE)
    }
    #[test]
    fn continue_matches_picker_order_and_skips_unavailable_sessions() {
        let cwd = Path::new("workspace");
        let mut older = item(1, 0, "active today", "workspace");
        older.created -= 4 * 86_400_000;
        let newer = item(2, 1, "created later", "workspace");
        let mut busy = item(3, 0, "also active", "workspace");
        busy.why_closed = Some("busy".into());
        let elsewhere = item(4, 0, "other project", "elsewhere");
        let all = [newer, busy, elsewhere, older];
        assert_eq!(latest_in_folder(&all, cwd).unwrap().id, "preview-1");
    }

    #[test]
    fn date_groups_sort_on_last_activity_in_local_calendar_days() {
        let all: Vec<_> = [31, 1, 7, 30, 0, 8, 2]
            .into_iter()
            .enumerate()
            .map(|(i, d)| item(i, d, "Sample", r"C:\fixture"))
            .collect();
        let p = Picker::new(&all, None, today());
        let groups: Vec<_> = p
            .rows
            .iter()
            .filter_map(|r| {
                if let Row::Group(g) = r {
                    Some(g.label())
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(
            groups,
            ["Today", "Yesterday", "Last 7 days", "Last 30 days", "Older"]
        );
        assert_eq!(p.items[0].meta.id, "preview-4");
        assert_eq!(p.items[0].date.len(), 5);
        assert_eq!(p.items.last().unwrap().date.len(), 10);
    }
    #[test]
    fn center_scroll_search_and_safety_of_resume() {
        let mut all: Vec<_> = (0..35)
            .map(|i| item(i, i as u64, "Title", r"C:\common"))
            .collect();
        all[3].title = "CJK sample 你好".into();
        all[3].cwd = r"C:\one".into();
        all[3].why_closed = Some("older".into());
        let mut p = Picker::new(&all, Some(&all[0].id), today());
        let l = Layout::new((82, 35), p.rows.len());
        assert!((l.x as isize - (82 - l.x - l.width) as isize).abs() <= 1);
        assert!((l.y as isize - (35 - l.y - l.height) as isize).abs() <= 1);
        assert!(p.resume_id().is_none());
        assert!(matches!(p.key(key(KeyCode::Down), l.slots), Action::Paint));
        assert!(matches!(p.key(key(KeyCode::Enter),l.slots),Action::Resume(id) if id=="preview-1"));
        assert!(matches!(
            p.key(
                term::KeyEvent::new_with_kind(
                    KeyCode::Enter,
                    KeyModifiers::NONE,
                    KeyEventKind::Repeat
                ),
                l.slots
            ),
            Action::Idle
        ));
        p.key(key(KeyCode::End), l.slots);
        let rows: Vec<_> = card(&mut p, l).iter().map(|r| markdown::clean(r)).collect();
        assert!(p.top > 0);
        assert!(
            rows.iter()
                .any(|r| r.contains(&p.items.last().unwrap().date))
        );
        p.query = "one cjk".into();
        p.filter();
        assert!(p.resume_id().is_none());
        assert_eq!(p.matches.len(), 1);
    }
    #[test]
    fn square_card_uses_fill_without_a_perimeter_outline() {
        let all: Vec<_> = (0..10)
            .map(|i| item(i, i as u64, "Sample", r"C:\fixture"))
            .collect();
        let mut p = Picker::new(&all, None, today());
        for size in [(83, 37), (42, 19)] {
            let l = Layout::new(size, p.rows.len());
            let rows = card(&mut p, l);
            let fill = sgr(BG, &" ".repeat(l.width));
            assert_eq!(rows.first(), Some(&fill));
            assert_eq!(rows.last(), Some(&fill));
            let pad = sgr(BG, " ");
            for row in &rows[1..rows.len() - 1] {
                assert!(row.starts_with(&pad) && row.ends_with(&pad));
            }
            assert!(rows.iter().all(|row| !row.contains(['╭', '╮', '╰', '╯'])));
            assert!(rows.iter().any(|row| row.contains("Today")));
        }
    }

    #[test]
    fn any_viewport_fits_and_only_changed_rows_repaint() {
        let all: Vec<_> = (0..31)
            .map(|i| {
                item(
                    i,
                    i as u64,
                    "An oversized session popup 你好 🧑‍💻 title for testing",
                    r"C:\fixture",
                )
            })
            .collect();
        let mut p = Picker::new(&all, None, today());
        for width in 1..=104 {
            for height in [1, 2, 4, 8, 11, 16, 24, 40] {
                let size = (width, height);
                let blank = Frame {
                    size,
                    rows: vec!["Backdrop 你好".into(); usize::from(height)],
                };
                let l = Layout::new(size, p.rows.len());
                let f = overlay(&blank, &mut p, l, true);
                assert!(
                    f.rows
                        .iter()
                        .all(|r| markdown::clean(r).width() < usize::from(width))
                );
                assert!(f.delta(Some(&f)).unwrap().is_empty());
                assert_eq!(f.rows.len(), usize::from(height));
            }
        }
        let size = (82, 35);
        let base = Frame {
            size,
            rows: vec!["background".into(); 35],
        };
        let l = Layout::new(size, p.rows.len());
        let a = overlay(&base, &mut p, l, true);
        p.step(1);
        let b = overlay(&base, &mut p, l, true);
        assert!(a.rows[0].contains(DIM));
        let monochrome = overlay(&base, &mut p, l, false);
        assert!(
            monochrome
                .rows
                .iter()
                .all(|r| !r.contains("38;5") && !r.contains("48;5"))
        );
        assert!(monochrome.rows.iter().any(|r| r.contains("Today")));
        let changed = a.rows.iter().zip(&b.rows).filter(|(l, r)| l != r).count();
        assert_eq!(changed, 2);
        let diff = String::from_utf8_lossy(&b.delta(Some(&a)).unwrap()).into_owned();
        assert!(!diff.contains("\x1b[2J"));
        assert_eq!(cells("a你b", 2, 4), " b");
    }
}
