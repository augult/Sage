//! The same layout pass produces both the visible transcript and its click targets.
//! Rows in terminal scrollback cannot receive input, so keep the viewport in Sage.
use super::activity::{Action, ToolView};
use super::command_card::{Card, Item, Kind, ResultLine};
use super::listing::Listing;
use super::{Paint, activity, markdown, sent_rows, theme};
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use sage_core::events::{Event, EventKind};
use sage_core::watches::WatchState;
use std::collections::BTreeMap;
use unicode_width::UnicodeWidthStr;

enum Content {
    Message(String),
    Output(String),
    ListRow(Listing),
    Command(Card),
    Reply(activity::Reply),
}

struct Block {
    content: Content,
    width: usize,
    rows: Vec<String>,
    buttons: Vec<(usize, Action)>,
}

impl Block {
    fn layout(&mut self, columns: usize, paint: &Paint) {
        if self.width == columns {
            return;
        }
        self.width = columns;
        self.buttons.clear();
        // Local output is written with a margin of two cells. Move it over to
        // the column of messages and answers.
        let shift = match self.content {
            Content::Message(_) | Content::Reply(_) | Content::Command(_) => 0,
            _ => theme::margin(columns),
        };
        let inner = columns - shift;
        self.rows = match &mut self.content {
            Content::Message(text) => sent_rows(text, inner, paint),
            Content::Reply(reply) => reply.rows(inner, paint, &mut self.buttons),
            Content::ListRow(row) => row.rows(inner, paint),
            Content::Command(card) => card.layout(inner, paint),
            Content::Output(text) => {
                let mut rows = vec![];
                for line in text.split('\n') {
                    let plain = markdown::clean(line);
                    if plain.width() < inner {
                        rows.push(line.to_string());
                    } else {
                        rows.extend(markdown::literal(&plain, inner.saturating_sub(1)));
                    }
                }
                rows
            }
        };
        for row in &mut self.rows {
            if !row.is_empty() {
                row.insert_str(0, &" ".repeat(shift));
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Target {
    row: usize,
    begin: usize,
    end: usize,
    block: usize,
    action: Action,
}

impl Target {
    /// The text of `row`, painted at row `at` of the screen.
    fn over(row: &str, at: usize, block: usize, action: Action) -> Self {
        let plain = markdown::clean(row);
        Self {
            row: at,
            begin: plain.len() - plain.trim_start_matches(' ').len(),
            end: plain.trim_end().width(),
            block,
            action,
        }
    }

    fn contains(&self, pos: (usize, usize)) -> bool {
        self.row == pos.0 && (self.begin..self.end).contains(&pos.1)
    }
}

#[derive(Default)]
pub(super) struct Timeline {
    blocks: Vec<Block>,
    // Other commands may print below a running reply.
    live: Option<usize>,
    command: Option<usize>,
    pub mode: ToolView,
    /// Whether replies show what the model thought.
    pub thoughts: bool,
    // None follows new output. While reading, keep the same first row.
    top: Option<usize>,
    start: usize,
    max_start: usize,
    height: usize,
    targets: Vec<Target>,
    focus: Option<(usize, Option<Action>)>,
    keyboard: Option<(usize, Action)>,
    reveal: Option<(usize, Action)>,
    /// A long output to show from its first line at the next paint.
    from_top: Option<usize>,
}

impl Timeline {
    fn push(&mut self, content: Content) {
        self.blocks.push(Block {
            content,
            width: 0,
            rows: vec![],
            buttons: vec![],
        });
    }

    /// What a running command prints belongs in its box.
    fn open_card(&mut self) -> Option<&mut Card> {
        let block = self.command.and_then(|id| self.blocks.get_mut(id))?;
        let Content::Command(card) = &mut block.content else {
            return None;
        };
        block.width = 0;
        Some(card)
    }

    pub fn output(&mut self, text: String) {
        match self.open_card() {
            Some(card) => card.items.push(Item::Text(text)),
            None => self.push(Content::Output(text)),
        }
    }

    pub fn list_row(&mut self, row: Listing) {
        match self.open_card() {
            Some(card) => card.items.push(Item::Row(row)),
            None => self.push(Content::ListRow(row)),
        }
    }

    /// Only actual user dispatch opens an attribution scope. Model replies,
    /// process output, approvals and other asynchronous events never join it.
    pub fn begin_command(&mut self, title: &str) {
        self.command = None;
        self.separate();
        let id = self.blocks.len();
        self.push(Content::Command(Card::new(title)));
        self.command = Some(id);
    }

    /// Keeps the running command's first line in view when its output is
    /// longer than the screen.
    pub fn show_from_top(&mut self) {
        self.from_top = self.command;
    }

    pub fn in_command(&self) -> bool {
        self.command.is_some()
    }

    pub fn end_command(&mut self) {
        self.command = None;
    }

    pub fn command_result(&mut self, label: &str, text: &str, kind: Kind) -> bool {
        let Some(card) = self.open_card() else {
            return false;
        };
        card.items.push(Item::Result(ResultLine {
            label: label.to_owned(),
            text: text.to_owned(),
            kind,
        }));
        true
    }

    /// A blank row before the next message or command, unless there is one.
    fn separate(&mut self) {
        if self
            .blocks
            .last()
            .is_some_and(|block| match &block.content {
                Content::Output(output) => output
                    .rsplit('\n')
                    .next()
                    .is_some_and(|line| !markdown::clean(line).trim().is_empty()),
                Content::ListRow(_) | Content::Command(_) => true,
                _ => false,
            })
        {
            self.push(Content::Output(String::new()));
        }
    }

    pub fn message(&mut self, text: &str) {
        self.message_with(text, Vec::new());
    }

    /// `notes` are painted rows that belong to the message, right under it.
    pub fn message_with(&mut self, text: &str, notes: Vec<String>) {
        self.follow();
        self.separate();
        self.push(Content::Message(text.to_owned()));
        for note in notes {
            self.output(note);
        }
        self.output(String::new());
    }

    /// Adds to the box of the last command what it could only say later.
    pub fn command_answer(&mut self, text: &str) {
        let last = self
            .blocks
            .iter()
            .rposition(|block| matches!(block.content, Content::Command(_)));
        self.command = last;
        self.command_result("", text, Kind::Normal);
        self.command = None;
    }

    pub fn set_mode(&mut self, mode: ToolView) {
        self.mode = mode;
        for block in &mut self.blocks {
            if let Content::Reply(reply) = &mut block.content {
                reply.set_mode(mode);
                block.width = 0;
            }
        }
        self.follow();
    }

    /// In the replies there are and in those to come.
    pub fn set_thoughts(&mut self, shown: bool) {
        self.thoughts = shown;
        for block in &mut self.blocks {
            if let Content::Reply(reply) = &mut block.content {
                reply.show_thoughts(shown);
                block.width = 0;
            }
        }
    }

    pub fn clear(&mut self) {
        *self = Self {
            mode: self.mode,
            thoughts: self.thoughts,
            ..Default::default()
        };
    }

    pub fn clear_preserving_command(&mut self) {
        let block = self
            .command
            .take()
            .and_then(|id| (id < self.blocks.len()).then(|| self.blocks.remove(id)));
        self.clear();
        if let Some(block) = block {
            self.command = Some(0);
            self.blocks.push(block);
        }
    }

    pub fn reply(&mut self, events: Vec<Event>) {
        if matches!(
            self.blocks.last().map(|block| &block.content),
            Some(Content::Command(_))
        ) {
            self.command = None;
            self.separate();
        }
        self.focus = Some((self.blocks.len(), None));
        let reply = activity::Reply::new(events, self.mode).with_thoughts(self.thoughts);
        self.push(Content::Reply(reply));
    }

    /// Whether every check passes, for the light in the footer. None before a
    /// check has run, and after a file has changed since the last one.
    pub fn checks(&self) -> Option<bool> {
        let mut states = BTreeMap::new();
        let mut stale = false;
        for block in &self.blocks {
            let Content::Reply(reply) = &block.content else {
                continue;
            };
            for event in reply.events() {
                match &event.kind {
                    EventKind::Watch { name, state, .. } => {
                        states.insert(name.as_str(), *state);
                        stale = false;
                    }
                    EventKind::StepEnd {
                        change: Some(_), ..
                    } => stale = true,
                    _ => {}
                }
            }
        }
        if states.values().any(|s| *s == WatchState::Fail) {
            (!stale).then_some(false)
        } else {
            (!stale && !states.is_empty() && states.values().all(|s| *s == WatchState::Pass))
                .then_some(true)
        }
    }

    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty()
    }

    pub fn live_events(&self) -> &[Event] {
        match self.live.map(|i| &self.blocks[i].content) {
            Some(Content::Reply(reply)) => reply.events(),
            _ => &[],
        }
    }

    // Keep a single event log for approvals, the live list and history. The
    // block has zero height until there is an actual tool or a final answer.
    pub fn record(&mut self, event: Event) -> bool {
        let id = *self.live.get_or_insert(self.blocks.len());
        if id == self.blocks.len() {
            let reply = activity::Reply::live(self.mode).with_thoughts(self.thoughts);
            self.push(Content::Reply(reply));
        }
        let block = &mut self.blocks[id];
        let Content::Reply(reply) = &mut block.content else {
            unreachable!()
        };
        if !reply.record(event, self.mode) {
            return false;
        }
        block.width = 0;
        self.focus_reply(id);
        // An approval may have removed the tool under the pointer.
        self.targets.retain(|t| t.block != id);
        true
    }

    /// More of what the model is thinking now. The spinner paints it.
    pub fn think(&mut self, text: &str) {
        if let Some(block) = self.live.and_then(|id| self.blocks.get_mut(id))
            && let Content::Reply(reply) = &mut block.content
            && reply.think(text)
        {
            block.width = 0;
        }
    }

    pub fn finish_live(&mut self) -> &[Event] {
        let Some(id) = self.live.take() else {
            return &[];
        };
        let block = &mut self.blocks[id];
        let Content::Reply(reply) = &mut block.content else {
            unreachable!()
        };
        reply.complete();
        block.width = 0;
        self.targets.retain(|t| t.block != id);
        let keep_heading = self.focus.filter(|(block, _)| *block == id);
        self.focus = keep_heading.or(Some((id, None)));
        reply.events()
    }

    fn focus_reply(&mut self, id: usize) {
        if self.focus.is_none_or(|(block, _)| block != id) {
            self.focus = Some((id, None));
        }
    }

    pub fn follow(&mut self) {
        self.keyboard = None;
        self.top = None;
        self.reveal = None;
        self.from_top = None;
    }

    pub fn remaining(&self) -> usize {
        self.max_start.saturating_sub(self.start)
    }

    pub fn scroll(&mut self, down: bool, rows: usize) {
        let start = if down {
            self.start.saturating_add(rows).min(self.max_start)
        } else {
            self.start.saturating_sub(rows)
        };
        self.start = start;
        self.top = (start < self.max_start).then_some(start);
        self.reveal = None;
        self.from_top = None;
    }

    pub fn page(&mut self, down: bool) {
        self.scroll(down, self.height.saturating_sub(2).max(1));
    }

    fn activate(&mut self, id: usize, action: Action) {
        let block = &mut self.blocks[id];
        if let Content::Reply(reply) = &mut block.content {
            reply.activate(action);
            block.width = 0;
            let heading = match action {
                Action::Thoughts => Action::Thoughts,
                _ => Action::Tools,
            };
            self.focus = Some((id, Some(heading)));
            self.reveal = match action {
                Action::Output(i) => Some((id, Action::Tool(i))),
                _ => Some((id, action)),
            };
        }
    }

    /// Traverse only currently visible disclosures without borrowing Tab or the draft cursor.
    pub fn next_control(&mut self) {
        if self.targets.is_empty() {
            self.keyboard = None;
            return;
        }
        let current = self
            .keyboard
            .or_else(|| self.focus.and_then(|(id, action)| action.map(|a| (id, a))));
        let i = current
            .and_then(|key| self.targets.iter().position(|t| (t.block, t.action) == key))
            .map_or(0, |i| (i + 1) % self.targets.len());
        let next = self.targets[i];
        self.keyboard = Some((next.block, next.action));
    }

    pub fn toggle_focused(&mut self) {
        if let Some((id, action)) = self.keyboard {
            if self
                .targets
                .iter()
                .any(|t| t.block == id && t.action == action)
            {
                self.activate(id, action);
                return;
            }
            self.keyboard = None;
        }
        if let Some((id, heading)) = self.focus
            && let Content::Reply(reply) = &self.blocks[id].content
            && let Some(action) = heading
                .filter(|&action| reply.has_heading(action))
                .or_else(|| reply.default_heading())
        {
            self.activate(id, action);
        }
    }

    fn at(&self, pos: (usize, usize)) -> Option<Target> {
        self.targets.iter().find(|t| t.contains(pos)).copied()
    }

    pub fn mouse(&mut self, mouse: MouseEvent) -> bool {
        let pos = (usize::from(mouse.row), usize::from(mouse.column));
        let hit = mouse.modifiers.is_empty().then(|| self.at(pos)).flatten();
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) if hit.is_some() => {
                self.keyboard = None;
                let target = hit.unwrap();
                self.activate(target.block, target.action);
            }
            MouseEventKind::ScrollUp if mouse.modifiers.is_empty() => self.scroll(false, 3),
            MouseEventKind::ScrollDown if mouse.modifiers.is_empty() => self.scroll(true, 3),
            _ => return false,
        }
        true
    }

    pub fn render(
        &mut self,
        banner: &[String],
        columns: usize,
        room: usize,
        paint: &Paint,
        active_phase: Option<&str>,
        flush: bool,
    ) -> String {
        self.height = room;
        self.targets.clear();
        let mut total = banner.len();
        // Keep the live phase in the same position as its own tool group,
        // even if other command output has appeared below the running reply.
        let phase_block = active_phase.map(|_| self.live.unwrap_or(self.blocks.len()));
        let mut phase_range = None;
        let reveal = self.reveal.take();
        let from_top = self.from_top.take();
        let mut anchor = None;
        let mut first = None;
        for (i, block) in self.blocks.iter_mut().enumerate() {
            block.layout(columns, paint);
            if phase_block == Some(i) {
                phase_range = Some(total..total + 1 + block.rows.len());
                total += 1;
            }
            if let Some((id, action)) = reveal
                && i == id
                && let Some((at, _)) = block.buttons.iter().find(|(_, a)| *a == action)
            {
                let next = block
                    .buttons
                    .iter()
                    .filter(|(row, _)| row > at)
                    .map(|(row, _)| *row)
                    .min()
                    .unwrap_or(block.rows.len());
                // Keep the summary still when the rest of the list fits below
                // the pointer. Reveal at least the top of a long result.
                // A section heading reveals the beginning of its own section,
                // never a different disclosure farther down the same reply.
                let limit = if action == Action::Tools { 9 } else { 18 };
                let show = (next - at + 1).min(limit);
                anchor = Some((total + at, show));
            }
            // With the blank row above it.
            if from_top == Some(i) {
                first = Some(total.saturating_sub(1));
            }
            total += block.rows.len();
        }
        if phase_block == Some(self.blocks.len()) {
            phase_range = Some(total..total + 1);
            total += 1;
        }
        // `flush` ends on text: the caller draws the blank row that follows.
        if flush {
            total -= self.blocks[phase_block.unwrap_or(0)..]
                .iter()
                .rev()
                .flat_map(|block| block.rows.iter().rev())
                .take_while(|row| markdown::clean(row).trim().is_empty())
                .count();
        }
        self.max_start = total.saturating_sub(room);
        let mut start = first
            .or(self.top)
            .unwrap_or(self.max_start)
            .min(self.max_start);
        if let Some((header, length)) = anchor {
            start = self
                .start
                .min(self.max_start)
                .min(header)
                .max((header + length.min(room)).saturating_sub(room));
        }
        self.start = start;
        self.top = (start < self.max_start).then_some(start);
        let mut painted = String::new();
        let mut offset = 0;
        // Pin the phase only while the viewport begins inside its own live
        // details. Scrolling back to an older reply doesn't move that reply.
        let pinned = phase_range
            .as_ref()
            .is_some_and(|range| room >= 2 && start > range.start && start < range.end);
        let thinker = self.live.filter(|&id| {
            matches!(&self.blocks[id].content, Content::Reply(reply) if reply.opens_from_phase())
        });
        if pinned {
            if let (Some(block), Some(row)) = (thinker, active_phase) {
                self.targets
                    .push(Target::over(row, 0, block, Action::Thoughts));
            }
            painted.push_str(active_phase.unwrap_or_default());
            painted.push('\n');
        }
        // Replace the first clipped detail row rather than increasing the
        // viewport height or shifting any of the click coordinates.
        // Do not replace the only tool heading in a short live viewport.
        let keep_summary = pinned
            && phase_range
                .as_ref()
                .is_some_and(|range| start == range.start + 1);
        let clip = start + usize::from(pinned && !keep_summary);
        let end = (start + room).min(total) - usize::from(keep_summary);
        // None uses a normal row slice; a separate one-row block owns the
        // borrowed phase only for this paint, without invalidating layout.
        let phase_rows = active_phase.map(str::to_owned).map(|row| [row]);
        for (i, is_phase, rows) in
            std::iter::once((None, false, banner)).chain((0..=self.blocks.len()).flat_map(|i| {
                let phase = phase_rows.as_ref().filter(|_| phase_block == Some(i));
                let rows = self
                    .blocks
                    .get(i)
                    .map(|block| (Some(i), false, block.rows.as_slice()));
                phase
                    .map(|row| (None, true, row.as_slice()))
                    .into_iter()
                    .chain(rows)
            }))
        {
            if offset >= end {
                break;
            }
            let first = clip.saturating_sub(offset).min(rows.len());
            let end = (end - offset).min(rows.len());

            for (relative, row) in rows[first..end].iter().enumerate() {
                let index = first + relative;
                let button = match i {
                    Some(block) => self.blocks[block]
                        .buttons
                        .iter()
                        .find(|(line, _)| *line == index)
                        .map(|&(_, action)| (block, action)),
                    None => thinker
                        .filter(|_| is_phase)
                        .map(|block| (block, Action::Thoughts)),
                };
                if let Some((block, action)) = button {
                    let at = offset + index - start + usize::from(keep_summary);
                    let target = Target::over(row, at, block, action);
                    if self.keyboard == Some((block, action)) {
                        painted.push_str(&selected(row, paint));
                    } else {
                        painted.push_str(row);
                    }
                    self.targets.push(target);
                } else {
                    painted.push_str(row);
                }
                painted.push_str("\r\n");
            }
            offset += rows.len();
        }
        painted
    }
}

/// A row that Shift+F2 went to, which F2 would open.
fn selected(row: &str, paint: &Paint) -> String {
    let plain = markdown::clean(row);
    let text = plain.trim_start_matches(' ');
    let indent = &plain[..plain.len() - text.len()];
    format!("{indent}{}", theme::strong(paint, theme::SAGE, text))
}

/// The box at the top of the chat: the version, then the model the next
/// message goes to and the folder it works in.
pub(super) fn header(
    version: &str,
    model: Option<&str>,
    folder: &str,
    columns: usize,
    paint: &Paint,
) -> Vec<String> {
    let clean = |text: &str| -> String {
        markdown::clean(text)
            .chars()
            .filter(|c| !c.is_control())
            .collect()
    };
    let indent = theme::indent(columns);
    // The version stands in the column of the values under it.
    let title = format!("sage    {version}");
    let fields = [
        ("model   ", model.map(clean).unwrap_or_default()),
        ("folder  ", clean(folder)),
    ];
    let fields = fields.into_iter().filter(|(_, value)| !value.is_empty());
    let name = theme::strong(paint, theme::SAGE, "sage");
    let number = theme::tint(paint, theme::DIM, version);
    let label = |text: &str| theme::tint(paint, theme::MUTED, text);
    let told = |value: &str| {
        let tone = if value.starts_with("no key") {
            theme::AMBER
        } else {
            theme::BODY
        };
        theme::tint(paint, tone, value)
    };
    // Outside the text: the margins, two borders, a cell of padding on each
    // side and the last column of the terminal, which stays free.
    let most = columns.saturating_sub(2 * theme::margin(columns) + 5);
    let mut rows = vec![String::new()];
    if most >= 16 {
        let fields = fields
            .map(|(key, value)| {
                let room = most - key.width();
                // A long folder keeps its last name.
                let value = match value.rsplit_once(std::path::MAIN_SEPARATOR) {
                    Some((_, last)) if key.starts_with("folder") && value.width() > room => {
                        format!("…{}{last}", std::path::MAIN_SEPARATOR)
                    }
                    _ => value,
                };
                (key, theme::fit(&value, room))
            })
            .collect::<Vec<_>>();
        let inside = fields
            .iter()
            .map(|(key, value)| key.width() + value.width())
            .fold(title.width(), usize::max);
        let edge = |text: &str| theme::tint(paint, theme::SAGE, text);
        let bar = "─".repeat(inside + 2);
        let row = |width: usize, text: String| {
            let pad = " ".repeat(inside.saturating_sub(width));
            format!("{indent}{} {text}{pad} {}", edge("│"), edge("│"))
        };
        rows.push(format!("{indent}{}", edge(&format!("╭{bar}╮"))));
        rows.push(row(title.width(), format!("{name}    {number}")));
        for (key, value) in fields {
            rows.push(row(
                key.width() + value.width(),
                format!("{}{}", label(key), told(&value)),
            ));
        }
        rows.push(format!("{indent}{}", edge(&format!("╰{bar}╯"))));
    } else {
        // No room for a box: the same lines without one.
        let width = columns.saturating_sub(theme::margin(columns) + 1);
        rows.push(if title.width() <= width {
            format!("{indent}{name}    {number}")
        } else {
            format!("{indent}{}", markdown::clip("sage", width))
        });
        for (key, value) in fields {
            let line = theme::fit(&format!("{key}{value}"), width);
            rows.push(format!("{indent}{}", label(&line)));
        }
    }
    rows.push(String::new());
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyModifiers;
    use sage_core::events::{EventKind, FinishStatus};

    #[test]
    fn the_box_at_the_top_holds_the_version_model_and_folder() {
        let folder = "~/workspace/日本語/very-long-workspace-folder";
        let model = Some("deepseek-v4.1-flash via custom");
        for columns in [6, 12, 21, 27, 33, 48, 100, 220] {
            for color in [false, true] {
                let rows: Vec<_> = header("0.4.9", model, folder, columns, &Paint { on: color })
                    .iter()
                    .map(|line| markdown::clean(line))
                    .collect();
                assert!(rows.iter().all(|row| row.width() < columns), "{rows:?}");
                if columns >= 100 {
                    assert_eq!(rows.len(), 7, "{rows:?}");
                    assert!(rows[1].trim_start().starts_with('╭'));
                    assert!(rows[2].contains("sage    0.4.9"));
                    assert!(rows[3].contains("model   deepseek-v4.1-flash via custom"));
                    assert!(rows[4].contains("folder  ~/workspace/"));
                    assert!(rows[5].trim_start().starts_with('╰'));
                    // One space inside the border, on both sides.
                    assert!(rows[2].trim_start().starts_with("│ sage"), "{rows:?}");
                    assert!(rows[4].ends_with(" │") && !rows[4].ends_with("  │"));
                }
                // Where there is a box, its right edge lines up.
                if rows[1].contains('╭') {
                    assert!(
                        rows[1..rows.len() - 1]
                            .iter()
                            .all(|row| row.width() == rows[1].width()),
                        "{rows:?}"
                    );
                }
            }
        }
        let paint = Paint { on: false };
        let without = header("0.4.9", None, "~/a", 60, &paint).join("\n");
        assert!(!without.contains("model"), "{without}");
    }

    fn hit(kind: MouseEventKind, row: usize) -> MouseEvent {
        MouseEvent {
            kind,
            column: 7,
            row: row as u16,
            modifiers: KeyModifiers::NONE,
        }
    }
    fn reply(name: &str) -> Vec<Event> {
        vec![
            Event {
                seq: 1,
                ts: 0,
                kind: EventKind::Model {
                    turn: 1,
                    content: String::new(),
                    reasoning: format!("details {name}"),
                    calls: vec![],
                    usage: Default::default(),
                    cost: None,
                    finish: String::new(),
                    ms: 1400,
                    repairs: 0,
                    thought_ms: 3_400,
                },
            },
            Event {
                seq: 2,
                ts: 1400,
                kind: EventKind::Finish {
                    status: FinishStatus::Done,
                    summary: format!("answer {name}"),
                    verified: true,
                    evidence: String::new(),
                },
            },
        ]
    }
    fn view(t: &mut Timeline, cols: usize, rows: usize) -> String {
        t.render(&[], cols, rows, &Paint { on: true }, None, false)
    }
    /// The rows as a reader sees them.
    fn seen(t: &mut Timeline, cols: usize, rows: usize) -> String {
        markdown::clean(&view(t, cols, rows))
    }

    fn step(idx: u32, result: Option<sage_core::tools::StepStatus>) -> Event {
        let tool = "shell".into();
        let call_id = "reused-id".into();
        let kind = match result {
            None => EventKind::StepStart {
                turn: 1,
                idx,
                call_id,
                tool,
                summary: format!("cmd-{idx}"),
                expect: None,
            },
            Some(status) => EventKind::StepEnd {
                turn: 1,
                idx,
                call_id,
                tool,
                status,
                observation: format!("result-{idx}"),
                ms: 12,
                hidden_bytes: 0,
                violations: vec![],
                explicit: true,
                change: None,
            },
        };
        Event {
            seq: 2 * u64::from(idx) + 2 + u64::from(result.is_some()),
            ts: 40,
            kind,
        }
    }

    #[test]
    fn a_flush_view_ends_on_text_and_can_still_scroll() {
        let p = Paint { on: true };
        let blank = |shown: &str| shown.lines().last().unwrap().trim().is_empty();
        let mut t = Timeline::default();
        t.message("Hello");
        for rows in [4, 30] {
            assert!(blank(&markdown::clean(&t.render(
                &[],
                60,
                rows,
                &p,
                None,
                false
            ))));
            let shown = markdown::clean(&t.render(&[], 60, rows, &p, None, true));
            assert!(shown.lines().last().unwrap().ends_with("Hello"), "{shown}");
        }
        for _ in 0..15 {
            t.message("Earlier message");
        }
        t.render(&[], 60, 10, &p, None, true);
        assert_eq!(t.remaining(), 0);
        t.scroll(false, 3);
        t.render(&[], 60, 10, &p, None, true);
        assert_eq!(t.remaining(), 3);
        t.follow();
        // What a run is doing stays in view, before and after its first step.
        for started in [false, true] {
            if started {
                t.record(step(0, None));
            }
            let shown = t.render(&[], 60, 10, &p, Some("  Thinking"), true);
            let shown = markdown::clean(&shown);
            assert!(shown.contains("Thinking") && !blank(&shown), "{shown}");
        }
    }

    #[test]
    fn one_live_phase_stays_above_tools_without_displacing_click_targets() {
        let mut t = Timeline::default();
        t.reply(reply("previous"));
        t.record(step(0, None));
        let p = Paint { on: false };
        let thinking = t.render(&[], 48, 20, &p, Some("  ⠋  Thinking · 1s"), false);
        let targets = t.targets.clone();
        let spinning = t.render(&[], 48, 20, &p, Some("  ⠙  Thinking · 1s"), false);
        assert!(thinking.find("Thinking").unwrap() < thinking.find("1 tool").unwrap());
        assert_eq!(spinning, thinking.replace('⠋', "⠙"));
        assert!(t.targets == targets);
        assert!(spinning.contains("answer previous"));
        assert!(t.render(&[], 48, 20, &p, None, false).contains("1 tool"));
        let narrow = t.render(&[], 23, 2, &p, Some("  ⠋  Thinking · 1s"), false);
        assert!(narrow.find("Thinking").unwrap() < narrow.find("1 tool").unwrap());
        assert_eq!(t.targets[0].row, 1);
        t.record(step(0, Some(sage_core::tools::StepStatus::Ok)));
        t.finish_live();
        let done = t.render(&[], 48, 20, &p, None, false);
        assert!(done.contains("› 1 tool") && !done.contains("Thinking"));
    }

    /// A reply with one finished step, named after the reply.
    fn tooled(name: &str) -> Vec<Event> {
        let mut events = reply(name);
        let mut start = step(0, None);
        if let EventKind::StepStart { summary, .. } = &mut start.kind {
            *summary = format!("run {name}");
        }
        events.insert(1, start);
        events.insert(2, step(0, Some(sage_core::tools::StepStatus::Ok)));
        events
    }

    #[test]
    fn tools_fold_into_one_list_and_keep_open_rows_at_small_widths() {
        for columns in [24, 48, 96] {
            let mut t = Timeline::default();
            t.reply(tooled("first"));
            t.reply(reply("other"));
            let closed = seen(&mut t, columns, 24);
            assert!(closed.contains("› 1 tool"), "{closed}");
            // Thoughts show once /thinking is on.
            assert!(!closed.contains("details first") && !closed.contains("run first"));
            let click = MouseEventKind::Down(MouseButton::Left);
            let row = |t: &Timeline, action| {
                t.targets
                    .iter()
                    .find(|x| x.block == 0 && x.action == action)
                    .unwrap()
                    .row
            };
            let at = row(&t, Action::Tools);
            t.mouse(hit(click, at));
            let open = seen(&mut t, columns, 24);
            assert!(open.contains("⌄ 1 tool") && open.contains("run first"));
            assert!(!open.contains("result-0"));
            let at = row(&t, Action::Tool(0));
            t.mouse(hit(click, at));
            assert!(seen(&mut t, columns, 24).contains("result-0"));
            // F2 after a row folds the whole list, and brings it back as it was.
            t.toggle_focused();
            let folded = seen(&mut t, columns, 24);
            assert!(!folded.contains("run first") && !folded.contains("result-0"));
            t.toggle_focused();
            assert!(seen(&mut t, columns, 24).contains("result-0"));
        }
    }

    #[test]
    fn every_reply_gets_its_thoughts_while_they_are_on() {
        let click = MouseEventKind::Down(MouseButton::Left);
        for columns in [24, 90] {
            let mut t = Timeline::default();
            t.reply(tooled("first"));
            t.reply(reply("other"));
            assert!(!seen(&mut t, columns, 40).contains("Thought"));
            t.set_thoughts(true);
            // Also in those that come later.
            t.record(reply("live").remove(0));
            let on = seen(&mut t, columns, 40);
            assert_eq!(on.matches("› Thought for 3 seconds").count(), 3, "{on}");
            assert!(on.find("Thought for").unwrap() < on.find("1 tool").unwrap());
            assert!(!on.contains("details"));
            let targets: Vec<_> = t
                .targets
                .iter()
                .filter(|x| x.action == Action::Thoughts)
                .copied()
                .collect();
            assert!(t.mouse(hit(click, targets[1].row)));
            let one = seen(&mut t, columns, 40);
            assert!(one.contains("⌄ Thought for") && one.contains("│ details other"));
            assert!(!one.contains("details first") && !one.contains("details live"));
            // F2 closes the list that was opened last.
            t.toggle_focused();
            assert!(!seen(&mut t, columns, 40).contains("details other"));
            t.toggle_focused();
            t.set_thoughts(false);
            let off = seen(&mut t, columns, 40);
            assert!(!off.contains("Thought") && !off.contains("details other"));
            assert!(off.contains("answer first") && off.contains("› 1 tool"));
        }
    }

    #[test]
    fn the_thinking_line_opens_what_the_model_thinks_right_now() {
        let p = Paint { on: false };
        let phase = Some("   ⠋ Thinking · 1s");
        let mut t = Timeline::default();
        t.set_thoughts(true);
        t.message("question");
        t.record(step(0, None));
        t.finish_live();
        t.record(Event {
            seq: 5,
            ts: 5,
            kind: EventKind::TurnStart {
                turn: 1,
                effort: "high".into(),
            },
        });
        let draw = |t: &mut Timeline, rows| t.render(&[], 60, rows, &p, phase, false);
        draw(&mut t, 20);
        let on_phase = |t: &Timeline| {
            t.targets
                .iter()
                .find(|x| x.action == Action::Thoughts)
                .copied()
        };
        assert!(on_phase(&t).is_none(), "nothing to open yet");
        t.think("first idea");
        let closed = draw(&mut t, 20);
        assert!(!closed.contains("first idea") && !closed.contains("Thought"));
        let at = on_phase(&t).expect("a button");
        let line = closed.lines().nth(at.row).unwrap();
        assert!(line.contains("Thinking"), "{line:?}");
        assert!(t.mouse(hit(MouseEventKind::Down(MouseButton::Left), at.row)));
        t.think(", second idea");
        assert!(draw(&mut t, 20).contains("│ first idea, second idea"));
        // Longer than the screen, the line stays at its top and closes it again.
        t.think(&"\nmore".repeat(30));
        let long = draw(&mut t, 8);
        assert!(long.lines().next().unwrap().contains("Thinking"));
        assert_eq!(on_phase(&t).unwrap().row, 0);
        // Once it is over, it has a line of its own, open as it was.
        t.record(reply("live").remove(0));
        let over = draw(&mut t, 20);
        assert!(over.contains("⌄ Thought for 3 seconds") && over.contains("│ details live"));
        assert!(!over.contains("first idea"));
    }

    #[test]
    fn tools_update_in_place_even_with_other_output_and_reused_call_ids() {
        use sage_core::tools::StepStatus;
        let mut t = Timeline::default();
        t.message("test");
        let before = view(&mut t, 82, 50);
        let mut events = reply("done");
        t.record(events.remove(0));
        assert_eq!(view(&mut t, 82, 50), before);
        t.record(step(0, None));
        let closed = view(&mut t, 82, 50);
        assert!(closed.contains("1 tool") && !closed.contains("cmd-0"));
        let click = MouseEventKind::Down(MouseButton::Left);
        assert!(t.mouse(hit(click, t.targets[0].row)));
        let opened = seen(&mut t, 82, 50);
        assert!(opened.contains("◇ running cmd-0"), "{opened}");
        assert!(!opened.contains("│"));
        assert!(t.mouse(hit(click, t.targets[1].row)));
        let details = seen(&mut t, 82, 50);
        assert!(details.contains("│ running") && !details.contains("No output"));
        t.output("status lookup".into());
        t.record(step(0, Some(StepStatus::Ok)));
        t.record(step(1, None));
        let next = seen(&mut t, 82, 50);
        assert!(next.contains("result-0") && next.contains("· ok"));
        assert!(next.contains("running cmd-1") && next.contains("2 tools"));
        assert!(next.contains("status lookup"));
        t.record(step(1, Some(StepStatus::Surprise)));
        t.record(events.remove(0));
        let history = t.finish_live().to_vec();
        // The list stays as the reader left it: open, with one row opened.
        let finished = seen(&mut t, 82, 50);
        assert_eq!(finished.matches("⌄ 2 tools").count(), 1, "{finished}");
        assert!(finished.contains("answer done") && finished.contains("result-0"));
        assert!(finished.contains("unexpected") && finished.contains("got        result-1"));
        assert!(!finished.contains("· live"));
        t.toggle_focused();
        let collapsed = seen(&mut t, 82, 50);
        assert!(collapsed.contains("answer done") && collapsed.contains("› 2 tools"));
        assert!(!collapsed.contains("result-0") && !collapsed.contains("surprise"));
        t.toggle_focused();
        let _ = view(&mut t, 82, 50);
        let row = t
            .targets
            .iter()
            .find(|target| target.action == Action::Tool(1))
            .unwrap()
            .row;
        assert!(t.mouse(hit(click, row)));
        let both = view(&mut t, 82, 50);
        assert!(both.contains("result-1") && both.contains("unexpected"));
        let mut replay = Timeline::default();
        replay.set_mode(ToolView::Full);
        replay.message("test");
        replay.reply(history);
        replay.output("status lookup".into());
        assert_eq!(
            markdown::clean(&view(&mut replay, 82, 50)),
            markdown::clean(&both)
        );
    }

    #[test]
    fn completed_and_error_replies_fold_their_tools() {
        for status in [FinishStatus::Done, FinishStatus::Error] {
            let mut t = Timeline::default();
            let mut mixed = reply("fixture");
            if let EventKind::Finish { status: s, .. } = &mut mixed[1].kind {
                *s = status;
            }
            mixed.insert(1, step(0, None));
            mixed.insert(2, step(0, Some(sage_core::tools::StepStatus::Ok)));
            t.reply(mixed);
            let closed = seen(&mut t, 48, 24);
            assert!(closed.contains("› 1 tool") && !closed.contains("cmd-0"));
            assert_eq!(t.targets[0].action, Action::Tools);
            t.toggle_focused();
            let opened = seen(&mut t, 48, 24);
            assert!(opened.contains("cmd-0"));
            assert_eq!(
                opened.contains("Stopped due to an error"),
                status == FinishStatus::Error
            );
        }
    }

    #[test]
    fn manual_folds_survive_new_steps_and_an_interrupted_step_is_not_left_running() {
        use sage_core::tools::StepStatus;
        let mut t = Timeline::default();
        t.set_mode(ToolView::Full);
        t.record(step(0, None));
        assert!(seen(&mut t, 72, 32).contains("running cmd-0"));
        let row = t.targets[0].row;
        assert!(t.mouse(hit(MouseEventKind::Down(MouseButton::Left), row)));
        t.record(step(0, Some(StepStatus::Ok)));
        t.record(step(1, None));
        let folded = seen(&mut t, 72, 32);
        assert!(folded.contains("2 tools") && !folded.contains("cmd-"));
        t.record(step(1, Some(StepStatus::Denied)));
        t.record(step(2, None));
        t.finish_live();
        let done = seen(&mut t, 72, 32);
        assert!(done.contains("› 2 tools · 1 denied") && !done.contains("cmd-"));
        t.toggle_focused();
        let open = seen(&mut t, 72, 32);
        assert!(open.contains("result-0") && !open.contains("running"));
        // What was not allowed stays on record; what never ran does not.
        assert!(open.contains("cmd-1") && !open.contains("cmd-2"));
        t.record(step(3, None));
        t.set_mode(ToolView::Compact);
        let compact = seen(&mut t, 72, 32);
        assert!(compact.contains("1 tool") && !compact.contains("cmd-"));
        t.set_mode(ToolView::Full);
        let full = seen(&mut t, 72, 32);
        assert!(full.contains("running cmd-3") && full.contains("result-0"));
    }

    #[test]
    fn the_check_light_goes_out_when_a_file_changes_after_the_check() {
        use sage_core::watches::WatchChange;
        let check = |state| Event {
            seq: 9,
            ts: 9,
            kind: EventKind::Watch {
                turn: 1,
                name: "tests".into(),
                cmd: "sh check.sh".into(),
                state,
                change: WatchChange::Changed,
                detail: String::new(),
            },
        };
        let mut t = Timeline::default();
        assert_eq!(t.checks(), None);
        t.record(check(WatchState::Fail));
        assert_eq!(t.checks(), Some(false));
        t.record(check(WatchState::Pass));
        assert_eq!(t.checks(), Some(true));
        let mut edit = step(1, Some(sage_core::tools::StepStatus::Ok));
        if let EventKind::StepEnd { change, .. } = &mut edit.kind {
            *change = Some(Default::default());
        }
        t.record(edit);
        assert_eq!(t.checks(), None);
        t.record(check(WatchState::Pass));
        assert_eq!(t.checks(), Some(true));
    }

    #[test]
    fn pointing_shows_nothing_and_a_click_never_routes_to_another() {
        let mut t = Timeline::default();
        for name in ["apple", "pear"] {
            t.message(name);
            t.reply(tooled(name));
        }
        let closed = view(&mut t, 90, 35);
        assert_eq!(t.targets.len(), 2);
        let y = t.targets[0].row;
        // The pointer alone changes nothing, and nothing is painted again for it.
        for at in [y, y + 1] {
            assert!(!t.mouse(hit(MouseEventKind::Moved, at)));
            assert_eq!(view(&mut t, 90, 35), closed);
        }
        t.mouse(hit(MouseEventKind::Down(MouseButton::Right), y));
        assert_eq!(view(&mut t, 90, 35), closed);
        // Shift+F2 marks where it went by the colour of the text.
        t.next_control();
        let marked = view(&mut t, 90, 35);
        for (i, (now, before)) in marked.lines().zip(closed.lines()).enumerate() {
            assert_eq!(now != before, i == y, "{now:?}");
            assert_eq!(markdown::clean(now), markdown::clean(before));
        }
        t.follow();
        let left = MouseEventKind::Down(MouseButton::Left);
        let second_list = |t: &Timeline| {
            t.targets
                .iter()
                .filter(|target| target.action == Action::Tools)
                .nth(1)
                .unwrap()
                .row
        };
        assert!(t.mouse(hit(left, y)));
        let first = seen(&mut t, 90, 35);
        assert!(first.contains("run apple") && !first.contains("run pear"));
        let pear = second_list(&t);
        assert!(t.mouse(hit(left, pear)));
        let both = seen(&mut t, 90, 35);
        assert!(both.contains("run apple") && both.contains("run pear"));
        assert!(t.mouse(hit(left, y)));
        let second = seen(&mut t, 90, 35);
        assert!(!second.contains("run apple") && second.contains("run pear"));
        assert_eq!(second.matches("answer apple").count(), 1);
    }

    #[test]
    fn keyboard_can_open_an_older_reply_without_closing_another() {
        let mut t = Timeline::default();
        for name in ["apple", "pear"] {
            t.message(name);
            t.reply(tooled(name));
        }
        view(&mut t, 90, 35);
        t.next_control();
        t.toggle_focused();
        assert!(seen(&mut t, 90, 35).contains("run apple"));
        // Past the opened row, on to the other list.
        t.next_control();
        t.next_control();
        t.toggle_focused();
        let both = seen(&mut t, 90, 35);
        assert!(both.contains("run pear") && both.contains("run apple"));
    }

    #[test]
    fn scrolling_and_reflow_regenerate_targets_for_visible_rows_only() {
        let mut t = Timeline::default();
        for i in 0..15 {
            t.message("A long message that wraps onto several rows in a narrow pane 漢字.");
            t.reply(tooled(&format!("item-{i:02}")));
        }
        let end = seen(&mut t, 96, 11);
        assert!(end.contains("answer item-14") && !end.contains("answer item-00"));
        t.scroll(false, usize::MAX);
        let start = seen(&mut t, 32, 13);
        assert!(start.contains("answer item-00"), "{start}");
        let caption = t.targets[0].row;
        assert!(t.mouse(hit(MouseEventKind::Down(MouseButton::Left), caption)));
        let first = seen(&mut t, 32, 13);
        assert!(first.contains("run item-00"), "{first}");
        assert_eq!(t.targets[0].row, caption);
        t.follow();
        let bottom = seen(&mut t, 90, 12);
        assert!(bottom.contains("answer item-14"));
        assert!(!bottom.contains("run item-00"));
        let last = t
            .targets
            .iter()
            .rev()
            .find(|target| target.action == Action::Tools)
            .unwrap()
            .row;
        assert!(t.mouse(hit(MouseEventKind::Down(MouseButton::Left), last)));
        let open = seen(&mut t, 90, 12);
        assert!(open.contains("run item-14"), "{open}");
        assert!(open.lines().all(|l| l.width() < 90));
    }
}
