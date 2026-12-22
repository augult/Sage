use super::hint_keys::{self, Key};
use super::*;
use crossterm::event::{MouseButton, MouseEventKind};
use crossterm::{cursor, queue};
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use unicode_segmentation::UnicodeSegmentation;

struct Raw;
impl Drop for Raw {
    fn drop(&mut self) {
        // The chat editor restores the cursor at the composer in its next frame.
        let _ = terminal::disable_raw_mode();
    }
}

#[derive(PartialEq, Eq)]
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
        let same_size = before.filter(|old| old.size == self.size);
        for (index, row) in self.rows.iter().enumerate() {
            if same_size.and_then(|old| old.rows.get(index)) == Some(row) {
                continue;
            }
            queue!(bytes, cursor::MoveTo(0, index as u16))?;
            write!(bytes, "{row}")?;
            queue!(bytes, terminal::Clear(terminal::ClearType::UntilNewLine))?;
        }
        queue!(bytes, terminal::EndSynchronizedUpdate)?;
        Ok(bytes)
    }
}

const MUTED: &str = "38;5;245";
const RULE: &str = "38;5;239";
const GREEN: &str = "38;5;108";
const SELECTED: &str = "48;5;236";
const FOCUSED: &str = "48;5;236;38;5;151";
const LOCKED: &str = "38;5;180";
const SEARCH_LIMIT: usize = 180;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Pane {
    Workspaces,
    Sessions,
    Search,
}

struct Item<'a> {
    meta: &'a SessionMeta,
    name: String,
    index_text: String,
    time: String,
}

struct Workspace<'a> {
    path: &'a str,
    name: String,
    tag: String,
    items: Vec<usize>,
}

struct Picker<'a> {
    items: Vec<Item<'a>>,
    groups: Vec<Workspace<'a>>,
    active: Option<usize>,
    group: usize, // 0 is "All workspaces"; actual groups start at 1.
    expanded: bool,
    matches: Vec<usize>,
    counts: Vec<usize>,
    selected: usize,
    left_top: usize,
    right_top: usize,
    pane: Pane,
    query: String,
}

impl<'a> Picker<'a> {
    fn new(all: &'a [SessionMeta], current: Option<&str>) -> Self {
        let mut groups: Vec<Workspace<'a>> = Vec::new();
        let mut by_path = HashMap::new();
        let mut active = None;
        let items: Vec<_> = all
            .iter()
            .enumerate()
            .map(|(i, meta)| {
                if Some(meta.id.as_str()) == current {
                    active = Some(i);
                }
                let index = *by_path.entry(meta.cwd.as_str()).or_insert_with(|| {
                    groups.push(Workspace {
                        path: &meta.cwd,
                        name: workspace_name(&meta.cwd),
                        tag: String::new(),
                        items: Vec::new(),
                    });
                    groups.len() - 1
                });
                groups[index].items.push(i);
                let mut name = listing::inline(&meta.title);
                if name.is_empty() {
                    name.push_str("Untitled session");
                }
                let path = listing::inline(&meta.cwd);
                Item {
                    meta,
                    index_text: format!("{} {}", name.to_lowercase(), path.to_lowercase()),
                    name,
                    time: stamp(meta.updated, true),
                }
            })
            .collect();
        let mut distinct = HashSet::new();
        let mut duplicates = HashSet::new();
        for group in &groups {
            let name = group.name.to_lowercase();
            if !distinct.insert(name.clone()) {
                duplicates.insert(name);
            }
        }
        for (index, group) in groups.iter_mut().enumerate() {
            if duplicates.contains(&group.name.to_lowercase()) {
                let separators = ['\\', '/'];
                let parent = group
                    .path
                    .trim_end_matches(separators)
                    .rsplit(separators)
                    .nth(1);
                group.tag = format!(" #{}", index + 1);
                if let Some(parent) = parent {
                    group.name.push_str(" · ");
                    group.name.push_str(&listing::inline(parent));
                }
            }
        }
        let counts = std::iter::once(items.len())
            .chain(groups.iter().map(|g| g.items.len()))
            .collect();
        Self {
            matches: (0..items.len()).collect(),
            selected: active.unwrap_or(0),
            items,
            groups,
            active,
            group: 0,
            expanded: true,
            counts,
            left_top: 0,
            right_top: 0,
            pane: Pane::Sessions,
            query: String::new(),
        }
    }

    fn item_index(&self) -> Option<usize> {
        self.matches.get(self.selected).copied()
    }

    fn resume_id(&self) -> Option<String> {
        if self.pane != Pane::Sessions {
            return None;
        }
        let index = self.item_index()?;
        let m = self.items[index].meta;
        (Some(index) != self.active && m.status != SessionStatus::Running && m.why_closed.is_none())
            .then(|| m.id.clone())
    }

    fn choose_group(&mut self, group: usize) -> bool {
        if self.group == group {
            return false;
        }
        self.group = group;
        self.filter();
        true
    }

    fn filter(&mut self) {
        // Preserve selection by identity while filtering, never by title.
        let selected = self.item_index();
        let lower = self.query.to_lowercase();
        let terms: Vec<_> = lower.split_whitespace().collect();
        let matched: Vec<_> = self
            .items
            .iter()
            .map(|i| terms.iter().all(|word| i.index_text.contains(word)))
            .collect();
        self.counts[0] = matched.iter().filter(|&&m| m).count();
        let mut all: Vec<usize> = (0..self.items.len()).collect();
        for (index, g) in self.groups.iter().enumerate() {
            self.counts[index + 1] = g.items.iter().filter(|&&i| matched[i]).count();
            if self.group == index + 1 {
                all.clone_from(&g.items);
            }
        }
        self.matches = all.into_iter().filter(|&i| matched[i]).collect();
        self.selected = selected
            .and_then(|i| self.matches.iter().position(|&m| m == i))
            .unwrap_or(0);
        self.right_top = 0;
    }

    fn group_count(&self) -> usize {
        if self.expanded {
            self.groups.len() + 1
        } else {
            1
        }
    }

    fn caption(&self, index: usize, width: usize) -> String {
        if let Some(g) = index.checked_sub(1).and_then(|i| self.groups.get(i)) {
            let w = width.saturating_sub(g.tag.width());
            format!("{}{}", ellipsis(&g.name, w), clip(&g.tag, width))
        } else {
            ellipsis("All workspaces", width)
        }
    }

    fn path(&self) -> &str {
        match self.pane {
            Pane::Workspaces if self.group > 0 => self.groups[self.group - 1].path,
            _ => self
                .item_index()
                .map_or("", |i| self.items[i].meta.cwd.as_str()),
        }
    }

    fn state(&self, index: usize) -> &'static str {
        let item = &self.items[index];
        if Some(index) == self.active {
            "current"
        } else if item.meta.why_closed.is_some() {
            "read-only"
        } else {
            state_word(item.meta)
        }
    }
}

fn workspace_name(path: &str) -> String {
    let path_name = path
        .trim_end_matches(['\\', '/'])
        .rsplit(['\\', '/'])
        .next();
    path_name
        .map(listing::inline)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if path.is_empty() {
                "Unknown folder".into()
            } else {
                listing::inline(path)
            }
        })
}

fn stamp(ms: u64, short: bool) -> String {
    use sage_core::util::{civil_date, now_ms};
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    if ms == 0 {
        return "Unknown date".into();
    }
    let secs = ms / 1_000;
    let (year, month, day) = civil_date(secs);
    let time = format!("{:02}:{:02}", (secs / 3600) % 24, (secs / 60) % 60);
    let now = now_ms() / 1000;
    match (short, now / 86_400, secs / 86_400) {
        (true, n, d) if n == d => format!("Today, {time}"),
        (true, n, d) if n == d + 1 => format!("Yesterday, {time}"),
        _ => format!("{} {day}, {year} {time}", MONTHS[month as usize - 1]),
    }
}

fn clip(text: &str, width: usize) -> &str {
    markdown::clip(text, width)
}

fn ellipsis(text: &str, width: usize) -> String {
    if text.width() <= width {
        text.into()
    } else if width == 0 {
        String::new()
    } else {
        format!("{}…", clip(text, width - 1))
    }
}

fn tail(text: &str, width: usize) -> &str {
    let mut used = 0;
    for (index, g) in text.grapheme_indices(true).rev() {
        used += g.width();
        if used > width {
            return &text[index + g.len()..];
        }
    }
    text
}

fn pad(text: &str, width: usize) -> String {
    let text = clip(text, width);
    format!("{text}{}", " ".repeat(width - text.width()))
}

fn end_at(text: &str, suffix: &str, width: usize) -> String {
    let suffix = clip(suffix, width);
    format!("{}{suffix}", pad(text, width - suffix.width()))
}

fn keep_visible(top: usize, selected: usize, rows: usize, total: usize) -> usize {
    selected
        .min(top.max(selected.saturating_add(1).saturating_sub(rows.max(1))))
        .min(total.saturating_sub(rows))
}

#[derive(Clone, Copy)]
struct Layout {
    width: usize,
    height: usize,
    left: Option<usize>,
    title: usize,
    start: usize,
    list_height: usize,
    stride: usize,
    footer: usize,
    details: usize,
    // Row, first column and width, shared by rendering and mouse hit testing.
    search: Option<(usize, usize, usize)>,
}

impl Layout {
    fn new(size: (u16, u16), pane: Pane) -> Self {
        let width = usize::from(size.0.saturating_sub(1)).max(1);
        let height = usize::from(size.1);
        let wide = width >= 70 && height >= 12;
        let left = wide.then_some((width / 3).clamp(23, 36));
        // The caption belongs to the host. This empty content row is a real inset,
        // so resizing or scaling the chrome can't move the search field into it.
        let title = usize::from(height >= 11);
        let footer = height.saturating_sub(if height >= 14 { 2 } else { 1 });
        let details = if height >= 16 {
            3
        } else if height >= 9 {
            2
        } else {
            0
        };
        let search = if width >= 62 && height >= 8 {
            Some((title, width - 29, 27))
        } else if (height >= 9 || (height >= 5 && pane == Pane::Search)) && width >= 16 {
            Some((title + 1, 2, (width - 4).min(35)))
        } else {
            None
        };
        let start = if height >= 5 {
            search.map_or(title, |(row, _, _)| row.max(title)) + 2
        } else {
            1
        };
        let list_height = footer.saturating_sub(start + details);
        let stride = if (pane != Pane::Workspaces || wide) && list_height >= 6 {
            2
        } else {
            1
        };
        Self {
            width,
            height,
            left,
            title,
            start,
            list_height,
            stride,
            footer,
            details,
            search,
        }
    }

    fn session_slots(self) -> usize {
        (self.list_height / self.stride).max(1)
    }
}

const STATE_CELLS: usize = 13;
const STATE_GAP: usize = 3;

fn session_line(
    title: &str,
    state: &str,
    selected: bool,
    width: usize,
    side_state: bool,
) -> String {
    let leader = if selected { "  › " } else { "    " };
    let title_cells = if side_state {
        width - STATE_CELLS - STATE_GAP
    } else {
        width
    };
    let title = ellipsis(title, title_cells.saturating_sub(leader.width()));
    let name = pad(&format!("{leader}{title}"), title_cells);
    if side_state {
        format!("{name}{}{}", " ".repeat(STATE_GAP), pad(state, STATE_CELLS))
    } else {
        name
    }
}

fn display_folder(path: &str, width: usize) -> String {
    let sep = if path.contains('\\') { "\\" } else { "/" };
    let mut parts = path.rsplit(['\\', '/']).filter(|p| !p.is_empty());
    let Some(leaf) = parts.next() else {
        return ellipsis(&listing::inline(path), width);
    };
    let parent = parts.next();
    let shown = match parent {
        Some(parent) if parts.next().is_some() => format!("…{sep}{parent}{sep}{leaf}"),
        Some(parent) => format!("{parent}{sep}{leaf}"),
        None => leaf.to_owned(),
    };
    let shown = listing::inline(&shown);
    if shown.width() > width && width > 1 {
        format!("…{}", tail(&shown, width - 1))
    } else {
        ellipsis(&shown, width)
    }
}

#[derive(Clone, Copy)]
enum PickerMark {
    Down,
    Forward,
}

impl PickerMark {
    fn glyph(self) -> char {
        match self {
            Self::Down => '⌄',
            Self::Forward => '›',
        }
    }
}
#[derive(Clone, Copy)]
enum PickerBand {
    Single,
    Top,
    Bottom,
}
fn paint_picker_row(paint: &Paint, row: &str, focus: bool, band: Option<PickerBand>) -> String {
    if band.is_some() {
        paint.wrap(if focus { FOCUSED } else { SELECTED }, row)
    } else {
        row.to_owned()
    }
}
fn render(p: &mut Picker<'_>, size: (u16, u16), paint: &Paint) -> Frame {
    let l = Layout::new(size, p.pane);
    let mut rows = vec![String::new(); l.height];
    let search_in_title = l.search.filter(|(row, _, _)| *row == l.title);
    let title_w = search_in_title.map_or(l.width, |(_, x, _)| x.saturating_sub(2));
    let title = clip("  /sessions", title_w);
    let info = format!("  {} saved", p.items.len());
    let info = clip(&info, title_w.saturating_sub(title.width()));
    rows[l.title] = paint.wrap(GREEN, title);
    rows[l.title].push_str(&paint.wrap(MUTED, info));
    if let Some((r, x, w)) = l.search {
        let space = if r == l.title {
            x.saturating_sub(title.width() + info.width())
        } else {
            x
        };
        let prompt = if p.query.is_empty() {
            "Search title or folder"
        } else {
            &p.query
        };
        let caret = if p.pane == Pane::Search { "▏" } else { "" };
        let room = w.saturating_sub(4 + caret.width());
        let shown = if p.pane == Pane::Search && !p.query.is_empty() && prompt.width() > room {
            format!("…{}", tail(prompt, room.saturating_sub(1)))
        } else {
            ellipsis(prompt, room)
        };
        let field = format!(" / {shown}{caret}");
        rows[r].push_str(&" ".repeat(space));
        if p.pane == Pane::Search {
            rows[r].push_str(&paint.wrap(FOCUSED, &pad(&field, w)));
        } else {
            rows[r].push_str(&paint.wrap(MUTED, &field));
        }
    }

    let left = l.left.unwrap_or(l.width);
    let right = l
        .left
        .map_or(l.width, |col| l.width.saturating_sub(col + 3));
    let show_left = l.left.is_some() || p.pane == Pane::Workspaces;
    let show_right = l.left.is_some() || p.pane != Pane::Workspaces;
    let rail = paint.wrap(RULE, " │ ");
    let left_focus = if p.pane == Pane::Workspaces {
        GREEN
    } else {
        MUTED
    };
    let right_focus = if p.pane == Pane::Sessions {
        GREEN
    } else {
        MUTED
    };
    let side_state = (l.left.is_some() && right >= 42) || (l.stride == 1 && right >= 30);
    let wide_state_column = l.left.is_some() && side_state;

    if l.start >= 2 && l.start < l.footer {
        let groups = "  WORKSPACES";
        let heading_room = if wide_state_column {
            right - STATE_CELLS - STATE_GAP
        } else {
            right
        };
        let context = p.caption(p.group, heading_room.saturating_sub(13));
        let sessions = format!("  SESSIONS / {}", context.to_uppercase());
        let label = if wide_state_column {
            format!(
                "{}{}{}",
                pad(&sessions, heading_room),
                " ".repeat(STATE_GAP),
                "STATE"
            )
        } else {
            ellipsis(&sessions, right)
        };
        rows[l.start - 1] = match (show_left, show_right) {
            (true, true) => format!(
                "{}{rail}{}",
                paint.wrap(left_focus, &pad(groups, left)),
                paint.wrap(right_focus, &label)
            ),
            (true, false) => paint.wrap(left_focus, clip(groups, left)),
            _ => paint.wrap(right_focus, &label),
        };
    }

    p.left_top = keep_visible(p.left_top, p.group, l.list_height, p.group_count());
    p.right_top = keep_visible(p.right_top, p.selected, l.session_slots(), p.matches.len());
    for r in 0..l.list_height {
        let mut line = String::new();
        if show_left {
            let g = p.left_top + r;
            if g < p.group_count() {
                let count = p.counts[g].to_string();
                let mark = if g == 0 {
                    Some(if p.expanded {
                        PickerMark::Down
                    } else {
                        PickerMark::Forward
                    })
                } else if g == p.group {
                    Some(PickerMark::Forward)
                } else {
                    None
                };
                let leader = mark.map_or("    ".to_owned(), |m| format!("  {} ", m.glyph()));
                let label = p.caption(g, left.saturating_sub(leader.width() + count.width() + 2));
                let body = end_at(&format!("{leader}{label}"), &format!(" {count} "), left);
                line = paint_picker_row(
                    paint,
                    &body,
                    g == p.group && p.pane == Pane::Workspaces,
                    (g == p.group).then_some(PickerBand::Single),
                );
            } else if l.left.is_some() {
                line = " ".repeat(left);
            }
        }
        if l.left.is_some() {
            line.push_str(&rail);
        }
        if show_right {
            let offset = r / l.stride;
            let position = p.right_top + offset;
            let sub = r % l.stride;
            if offset < l.session_slots() {
                if let Some(&i) = p.matches.get(position) {
                    let item = &p.items[i];
                    let selected = position == p.selected;
                    let status = p.state(i);
                    let body = if sub == 0 {
                        session_line(&item.name, status, selected, right, side_state)
                    } else if !side_state && right >= 32 {
                        let time_cols = right - STATE_CELLS - STATE_GAP;
                        format!(
                            "{}{}{}",
                            pad(
                                &ellipsis(&format!("    {}", item.time), time_cols),
                                time_cols
                            ),
                            " ".repeat(STATE_GAP),
                            pad(status, STATE_CELLS)
                        )
                    } else {
                        pad(&format!("    {}", item.time), right)
                    };
                    if selected {
                        let band = if l.stride == 1 {
                            PickerBand::Single
                        } else if sub == 0 {
                            PickerBand::Top
                        } else {
                            PickerBand::Bottom
                        };
                        line.push_str(&paint_picker_row(
                            paint,
                            &body,
                            sub == 0 && p.pane == Pane::Sessions,
                            Some(band),
                        ));
                    } else if sub == 1 {
                        line.push_str(&paint.wrap(MUTED, body.trim_end()));
                    } else {
                        line.push_str(body.trim_end());
                    }
                } else if r == 0 {
                    line.push_str(&paint.wrap(MUTED, clip("  No matching sessions", right)));
                }
            }
        }
        rows[l.start + r] = line;
    }

    if l.details > 0 {
        let available = l.width.saturating_sub(4);
        let summary = p
            .item_index()
            .filter(|_| p.pane != Pane::Workspaces)
            .map(|i| {
                let item = &p.items[i];
                if item.meta.why_closed.is_some() {
                    return ("Read-only".to_owned(), LOCKED);
                }
                if l.width < 30 {
                    return (p.state(i).to_owned(), MUTED);
                }
                if item.meta.updated == 0 {
                    return (String::new(), MUTED);
                }
                (format!("{} UTC", stamp(item.meta.updated, true)), MUTED)
            });
        let (summary, style) = summary.unwrap_or_else(|| (String::new(), MUTED));
        let summary = if summary.width() + 10 <= available {
            summary
        } else {
            String::new()
        };
        let gap = if summary.is_empty() { 0 } else { 3 };
        let folder = display_folder(p.path(), available.saturating_sub(summary.width() + gap));
        if !folder.is_empty() || !summary.is_empty() {
            let data = format!("  {folder}");
            let info = l.footer - if l.details == 3 { 2 } else { 1 };
            rows[info] = paint.wrap(MUTED, clip(&data, l.width));
            if !summary.is_empty() {
                rows[info].push_str(&" ".repeat(gap));
                rows[info].push_str(&paint.wrap(style, &summary));
            }
        }
    }

    let (help, caps, style): (&str, &[Key], &str) = match p.pane {
        Pane::Search => ("  Tab results   Esc back", &[Key::Esc], GREEN),
        Pane::Workspaces => (
            "  Tab sessions   ↑↓ browse   Esc back",
            &[Key::Browse, Key::Esc],
            MUTED,
        ),
        Pane::Sessions if p.resume_id().is_some() => (
            "  Tab panes   ↑↓ browse   Enter resume   Esc back",
            &[Key::Browse, Key::Enter, Key::Esc],
            MUTED,
        ),
        Pane::Sessions
            if l.details == 0
                && p.item_index()
                    .is_some_and(|i| p.items[i].meta.why_closed.is_some()) =>
        {
            (
                "  Read-only   Tab panes   ↑↓ browse   Esc back",
                &[Key::Browse, Key::Esc],
                LOCKED,
            )
        }
        Pane::Sessions => (
            "  Tab panes   ↑↓ browse   Esc back",
            &[Key::Browse, Key::Esc],
            MUTED,
        ),
    };
    let compact = match p.pane {
        Pane::Sessions if p.resume_id().is_some() => "↑↓  Enter resume  Esc",
        Pane::Search => "Tab results  Esc",
        _ => "↑↓ browse  Tab  Esc",
    };
    let help = if help.width() > l.width {
        compact
    } else {
        help
    };
    if l.height >= 2 {
        rows[l.footer] = hint_keys::marked(help, caps, l.width, paint.on, style)
            .unwrap_or_else(|| paint.wrap(style, clip(help, l.width)));
    }
    Frame { size, rows }
}

enum Action {
    Idle,
    Paint,
    Close,
    Resume(String),
}

impl Picker<'_> {
    fn key(&mut self, key: term::KeyEvent, l: Layout) -> Action {
        use Action::*;
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let text = key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT;
        if matches!(key.code, KeyCode::Char('c' | 'd')) && control {
            return Close;
        }
        let query_changed = match (self.pane, key.code) {
            (Pane::Search, KeyCode::Char(ch))
                if text && !ch.is_control() && self.query.len() + ch.len_utf8() <= SEARCH_LIMIT =>
            {
                self.query.push(ch);
                true
            }
            (Pane::Search, KeyCode::Backspace) if !self.query.is_empty() => {
                let idx = self
                    .query
                    .grapheme_indices(true)
                    .next_back()
                    .map(|(i, _)| i)
                    .unwrap_or(0);
                self.query.truncate(idx);
                true
            }
            (Pane::Search, KeyCode::Char('u')) if control && !self.query.is_empty() => {
                self.query.clear();
                true
            }
            _ => false,
        };
        if query_changed {
            self.filter();
            return Paint;
        }

        match key.code {
            KeyCode::Esc if self.pane == Pane::Search => {
                self.pane = Pane::Sessions;
                return Paint;
            }
            KeyCode::Esc => return Close,
            KeyCode::Char('f') if control => {
                if self.pane == Pane::Search {
                    return Idle;
                }
                self.pane = Pane::Search;
                return Paint;
            }
            KeyCode::Char('/') if self.pane != Pane::Search && text => {
                self.pane = Pane::Search;
                return Paint;
            }
            KeyCode::Tab | KeyCode::BackTab => {
                self.pane = if self.pane == Pane::Sessions {
                    Pane::Workspaces
                } else {
                    Pane::Sessions
                };
                return Paint;
            }
            // Tab/Right takes focus into Sessions; Enter in either other pane never resumes.
            KeyCode::Enter if key.kind == KeyEventKind::Press => {
                return self.resume_id().map_or(Idle, Resume);
            }
            KeyCode::Left if self.pane == Pane::Sessions => {
                self.pane = Pane::Workspaces;
                return Paint;
            }
            KeyCode::Left if self.pane == Pane::Workspaces && self.group > 0 => {
                self.choose_group(0);
                return Paint;
            }
            KeyCode::Left if self.pane == Pane::Workspaces && self.expanded => {
                self.expanded = false;
                return Paint;
            }
            KeyCode::Right if self.pane == Pane::Workspaces => {
                if !self.expanded {
                    self.expanded = true;
                } else {
                    self.pane = Pane::Sessions;
                }
                return Paint;
            }
            _ => {}
        }

        let (position, count, page) = match self.pane {
            Pane::Workspaces => (self.group, self.group_count(), l.list_height.max(1)),
            Pane::Sessions => (self.selected, self.matches.len(), l.session_slots()),
            Pane::Search => return Idle,
        };
        let last = count.saturating_sub(1);
        let next = match key.code {
            KeyCode::Up => position.saturating_sub(1),
            KeyCode::Down => position.saturating_add(1).min(last),
            KeyCode::PageUp => position.saturating_sub(page),
            KeyCode::PageDown => position.saturating_add(page).min(last),
            KeyCode::Home => 0,
            KeyCode::End => last,
            _ => return Idle,
        };
        if next == position {
            return Idle;
        }
        if self.pane == Pane::Workspaces {
            self.choose_group(next);
        } else {
            self.selected = next;
        }
        Paint
    }

    fn mouse(&mut self, col: usize, row: usize, l: Layout) -> Action {
        use Action::*;
        if l.search
            .is_some_and(|(r, x, w)| r == row && (x..x + w).contains(&col))
        {
            if self.pane == Pane::Search {
                return Idle;
            }
            self.pane = Pane::Search;
            return Paint;
        }
        let Some(n) = row.checked_sub(l.start).filter(|&n| n < l.list_height) else {
            return Idle;
        };
        let left_cell =
            l.left.is_some_and(|x| col < x) || (l.left.is_none() && self.pane == Pane::Workspaces);
        if left_cell {
            let g = n + self.left_top;
            if g >= self.group_count() {
                return Idle;
            }
            let focus_changed = self.pane != Pane::Workspaces;
            self.pane = Pane::Workspaces;
            let changed = self.choose_group(g);
            // The tree chevron (not the whole text row) toggles the root.
            if g == 0 && (1..=4).contains(&col) {
                self.expanded = !self.expanded;
                return Paint;
            }
            if changed || focus_changed {
                Paint
            } else {
                Idle
            }
        } else if l.left.is_none_or(|x| col >= x + 3) {
            let offset = n / l.stride;
            let position = offset + self.right_top;
            if offset >= l.session_slots() || position >= self.matches.len() {
                return Idle;
            }
            if self.pane == Pane::Sessions && self.selected == position {
                return Idle;
            }
            self.pane = Pane::Sessions;
            self.selected = position;
            Paint
        } else {
            Idle
        }
    }
}

pub(super) fn pick(
    all: &[SessionMeta],
    current: Option<&str>,
    color: bool,
) -> io::Result<Option<String>> {
    if all.is_empty() {
        return Ok(None);
    }
    terminal::enable_raw_mode()?;
    let _raw = Raw;
    let mut picker = Picker::new(all, current);
    let mut previous = None;
    let paint = Paint { on: color };
    loop {
        let size = terminal_dimensions();
        let frame = render(&mut picker, size, &paint);
        let bytes = frame.delta(previous.as_ref())?;
        if !bytes.is_empty() {
            let mut out = io::stderr().lock();
            out.write_all(&bytes)?;
            out.flush()?;
        }
        previous = Some(frame);
        loop {
            let layout = Layout::new(size, picker.pane);
            let action = match term::read()? {
                TermEvent::Key(key) if key.kind != KeyEventKind::Release => picker.key(key, layout),
                TermEvent::Mouse(event)
                    if event.kind == MouseEventKind::Down(MouseButton::Left) =>
                {
                    picker.mouse(usize::from(event.column), usize::from(event.row), layout)
                }
                TermEvent::Resize(..) => Action::Paint,
                // Motion, wheel and key releases must not repaint the modal.
                _ => Action::Idle,
            };
            match action {
                Action::Idle => {}
                Action::Paint => break,
                Action::Close => return Ok(None),
                Action::Resume(id) => return Ok(Some(id)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(n: usize, title: &str, cwd: &str) -> SessionMeta {
        SessionMeta {
            id: format!("20261221-040000-{n:04}"),
            title: title.into(),
            cwd: cwd.into(),
            provider: "custom".into(),
            model: "fixture".into(),
            mode: "default".into(),
            effort: "high".into(),
            simulated: false,
            created: 1_798_000_000_000,
            updated: 1_798_000_000_000,
            status: SessionStatus::Resumable,
            outcome: Some(FinishStatus::Yielded),
            verified: None,
            stats: Default::default(),
            skills: Vec::new(),
            goal: None,
            why_closed: None,
        }
    }

    fn key(code: KeyCode) -> term::KeyEvent {
        term::KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn groups_and_search_keep_paths_and_exact_selected_identity() {
        let all = [
            item(1, "Fix the header", r"C:\Design\Shared"),
            item(2, "Fix the header", r"C:\Tools\Shared"),
            item(3, "Check the contrast", r"C:\Design\Shared"),
        ];
        let wide = Layout::new((92, 25), Pane::Sessions);
        let mut p = Picker::new(&all, Some(&all[1].id));
        assert_eq!(p.counts, [3, 2, 1]);
        assert_ne!(p.caption(1, 9), p.caption(2, 9));
        assert!(p.caption(1, 20).contains("Design"));
        assert_eq!(p.item_index(), Some(1));
        assert_eq!(p.resume_id(), None);
        assert!(p.choose_group(1));
        assert_eq!(p.matches, [0, 2]);
        assert!(matches!(p.key(key(KeyCode::Down), wide), Action::Paint));
        assert_eq!(p.resume_id().as_deref(), Some(all[2].id.as_str()));
        p.pane = Pane::Search;
        p.query = "tools header".into();
        p.filter();
        assert_eq!(p.counts, [1, 0, 1]);
        assert!(p.matches.is_empty());
        assert_eq!(p.resume_id(), None);
        assert!(p.choose_group(0));
        assert_eq!(p.matches, [1]);
        assert_eq!(p.resume_id(), None);
    }

    #[test]
    fn resume_requires_explicit_enter_and_safe_saved_item() {
        let mut all = [
            item(1, "Saved", r"C:\Design"),
            item(2, "Locked", r"C:\Design"),
            item(3, "Running", r"C:\Design"),
            item(4, "Current", r"C:\Design"),
        ];
        all[1].status = SessionStatus::Closed;
        all[1].why_closed = Some("busy".into());
        all[2].status = SessionStatus::Running;
        let mut p = Picker::new(&all, Some(&all[3].id));
        let wide = Layout::new((92, 25), Pane::Sessions);
        assert_eq!(p.resume_id(), None);
        p.selected = 0;
        assert!(matches!(p.key(key(KeyCode::Enter),wide),Action::Resume(id) if id==all[0].id));
        let release =
            term::KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Repeat);
        assert!(matches!(p.key(release, wide), Action::Idle));
        for pane in [Pane::Search, Pane::Workspaces] {
            p.pane = pane;
            assert!(matches!(p.key(key(KeyCode::Enter), wide), Action::Idle));
        }
        p.pane = Pane::Sessions;
        for i in [1, 2, 3] {
            p.selected = i;
            assert!(matches!(p.key(key(KeyCode::Enter), wide), Action::Idle));
        }
        assert!(matches!(p.mouse(42, wide.start, wide), Action::Paint));
        assert!(matches!(p.mouse(42, wide.start, wide), Action::Idle));
        assert!(matches!(p.key(key(KeyCode::Esc), wide), Action::Close));
    }

    #[test]
    fn sixty_three_sessions_and_unicode_never_overflow_tiny_or_wide_rows() {
        let empty = Picker::new(&[], None);
        assert_eq!(empty.resume_id(), None);
        assert_eq!(pick(&[], None, false).unwrap(), None);
        let all: Vec<_> = (0..63)
            .map(|n| {
                item(
                    n,
                    "Title with åøæ, CJK 漢字, and a long wrapped title \x1b[2J",
                    r"C:\one\long parent\漢字\same project",
                )
            })
            .collect();
        let mut p = Picker::new(&all, None);
        p.selected = 62;
        for width in 1..=104 {
            for height in [1, 2, 4, 8, 11, 12, 16, 24, 40] {
                for pane in [Pane::Workspaces, Pane::Sessions, Pane::Search] {
                    p.pane = pane;
                    let frame = render(&mut p, (width, height), &Paint { on: false });
                    assert_eq!(frame.rows.len(), height as usize);
                    assert!(
                        frame
                            .rows
                            .iter()
                            .all(|r| r.width() <= usize::from(width.saturating_sub(1)).max(1)),
                        "{width} {height} {pane:?}: {:?}",
                        frame.rows
                    );
                    assert!(!frame.rows.iter().any(|r| r.contains('\x1b')));
                }
            }
        }
        assert_eq!(p.resume_id(), None);
        p.pane = Pane::Sessions;
        assert_eq!(p.resume_id().as_deref(), Some(all[62].id.as_str()));
    }

    #[test]
    fn layout_gives_search_a_caption_inset_and_title_and_state_three_blank_cells() {
        let cases = [(112, 26), (82, 20), (62, 18), (130, 12), (90, 9), (33, 9)];
        let full = "A deliberately long title with a whole grapheme 👩‍💻 and 漢字 kept together";
        for (columns, rows) in cases {
            let layout = Layout::new((columns, rows), Pane::Sessions);
            if rows >= 11 {
                assert!(layout.search.unwrap().0 > 0);
            }
            let right = layout
                .left
                .map_or(layout.width, |col| layout.width - col - 3);
            let line = session_line(full, "waiting", true, right, true);
            assert_eq!(line.width(), right);
            let end = line.split_once("waiting").unwrap().0;
            assert_eq!(end.width(), right - STATE_CELLS);
            assert!(end.ends_with("   "));
            assert!(end.trim_end().ends_with('…') || end.trim_end().ends_with("together"));
        }
        let title = session_line("漢字漢字漢字👩‍💻漢字漢字漢字", "read-only", false, 32, true);
        assert!(title.contains("…   "));
        assert!(!title.contains('\u{fffd}'));
    }

    #[test]
    fn concise_details_replace_duplicate_title_and_machine_path() {
        let all = [item(
            1,
            "A unique saved title",
            r"C:\Users\private-name\bench\Project\working folder",
        )];
        let mut picker = Picker::new(&all, None);
        let frame = render(&mut picker, (93, 25), &Paint { on: false });
        assert_eq!(
            frame
                .rows
                .iter()
                .filter(|row| row.contains("A unique saved title"))
                .count(),
            1
        );
        assert!(
            !frame
                .rows
                .iter()
                .any(|row| row.contains("private-name") || row.contains(r"C:\"))
        );
        let layout = Layout::new((93, 25), Pane::Sessions);
        assert!(frame.rows[0].is_empty() && frame.rows[layout.footer - 1].is_empty());
        assert!(frame.rows[layout.footer - 2].contains(r"…\Project\working folder"));
        assert!(frame.rows[layout.footer].contains("Enter resume"));
        assert_eq!(frame.rows[layout.footer + 1], "");
        let (r, x, _) = layout.search.unwrap();
        assert!(matches!(picker.mouse(x, r - 1, layout), Action::Idle));
        assert!(matches!(picker.mouse(x, r, layout), Action::Paint));
    }

    #[test]
    fn delta_only_changes_affected_rows_and_hides_caret_only_on_entry() {
        let old = Frame {
            size: (80, 4),
            rows: ["Saved sessions", "> Alpha", "  Beta", "  Gamma"]
                .map(String::from)
                .into(),
        };
        let current = Frame {
            size: (80, 4),
            rows: ["Saved sessions", "  Alpha", "> Beta", "  Gamma"]
                .map(String::from)
                .into(),
        };
        let entry = String::from_utf8(old.delta(None).unwrap()).unwrap();
        assert_eq!(entry.matches("\x1b[?25l").count(), 1);
        assert!(current.delta(Some(&current)).unwrap().is_empty());
        let delta = String::from_utf8(current.delta(Some(&old)).unwrap()).unwrap();
        assert!(delta.starts_with("\x1b[?2026h") && delta.ends_with("\x1b[?2026l"));
        assert!(delta.contains("> Beta") && delta.contains("  Alpha"));
        assert!(
            !delta.contains("Gamma") && !delta.contains("\x1b[2J") && !delta.contains("\x1b[?25")
        );
    }
}
