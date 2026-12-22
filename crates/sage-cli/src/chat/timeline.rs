//! The same layout pass produces both the visible transcript and its click targets.
//! Rows in terminal scrollback cannot receive input, so keep the viewport in Sage.
use super::activity::{Action, ToolView};
use super::command_chip::{Chip, Kind, ResultLine};
use super::listing::Listing;
use super::{ACCENT, Paint, activity, markdown, sent_rows};
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use sage_core::events::Event;
use unicode_width::UnicodeWidthStr;

enum Content {
    Message(String),
    Output(String),
    ListRow(Listing),
    ComposerNotice(Listing),
    Command(Chip),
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
        self.rows = match &mut self.content {
            Content::Message(text) if paint.on => sent_rows(text, columns),
            Content::Message(text) => markdown::literal(text, columns.saturating_sub(6))
                .iter()
                .map(|line| format!("  › {line}"))
                .collect(),
            Content::ListRow(row) | Content::ComposerNotice(row) => row.rows(columns, paint),
            Content::Reply(reply) => reply.rows(columns, paint, &mut self.buttons),
            Content::Command(chip) => chip.layout(columns, paint, &mut self.buttons),
            Content::Output(text) => {
                let mut rows = vec![];
                for line in text.split('\n') {
                    let plain = markdown::clean(line);
                    if plain.width() < columns {
                        rows.push(line.to_string());
                    } else {
                        rows.extend(markdown::literal(&plain, columns.saturating_sub(1)));
                    }
                }
                rows
            }
        };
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
    // None follows new output. While reading, keep the same first row.
    top: Option<usize>,
    start: usize,
    max_start: usize,
    height: usize,
    targets: Vec<Target>,
    hover: Option<(usize, usize)>,
    focus: Option<(usize, Option<Action>)>,
    keyboard: Option<(usize, Action)>,
    reveal: Option<(usize, Action)>,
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

    pub fn output(&mut self, text: String) {
        self.push(Content::Output(text));
    }

    pub fn list_row(&mut self, row: Listing) {
        self.push(Content::ListRow(row));
    }

    /// Only actual user dispatch opens an attribution scope. Model replies,
    /// process output, approvals and other asynchronous events never join it.
    pub fn begin_command(&mut self, title: &str, help: bool) {
        if matches!(
            self.blocks.last().map(|b| &b.content),
            Some(Content::Command(_))
        ) {
            self.output(String::new());
        }
        let id = self.blocks.len();
        self.push(Content::Command(Chip::new(title, help)));
        self.command = Some(id);
        if help {
            self.focus = Some((id, Some(Action::CommandDetails)));
        }
    }

    pub fn end_command(&mut self) {
        self.command = None;
    }

    pub fn command_result(&mut self, label: &str, text: &str, kind: Kind, gap: bool) -> bool {
        let Some(block) = self.command.and_then(|id| self.blocks.get_mut(id)) else {
            return false;
        };
        let Content::Command(chip) = &mut block.content else {
            return false;
        };
        chip.result.push(ResultLine {
            label: label.to_owned(),
            text: text.to_owned(),
            kind,
        });
        chip.gap |= gap;
        block.width = 0;
        true
    }

    pub fn composer_notice(&mut self, row: Listing) {
        self.push(Content::ComposerNotice(row));
    }

    /// The composer can add breathing room at the bottom, not in scrollback.
    /// The gap is only drawn when this notice is the last transcript block.
    pub fn composer_gap(&self) -> bool {
        self.top.is_none()
            && self.reveal.is_none()
            && self
                .blocks
                .last()
                .is_some_and(|block| match &block.content {
                    Content::ComposerNotice(_) => true,
                    Content::Command(chip) => chip.gap,
                    _ => false,
                })
    }

    pub fn composer_chip_gap(&self) -> bool {
        let last = self.blocks.len().saturating_sub(1);
        let returning_to_last = self.reveal == Some((last, Action::CommandDetails));
        (self.top.is_none() || returning_to_last)
            && self
                .blocks
                .last()
                .is_some_and(|block| matches!(&block.content, Content::Command(chip) if !chip.gap))
    }

    pub fn message(&mut self, text: &str) {
        self.follow();
        if self
            .blocks
            .last()
            .is_some_and(|block| match &block.content {
                Content::Output(output) => output
                    .rsplit('\n')
                    .next()
                    .is_some_and(|line| !markdown::clean(line).trim().is_empty()),
                Content::ListRow(_) | Content::ComposerNotice(_) | Content::Command(_) => true,
                _ => false,
            })
        {
            self.output(String::new());
        }
        self.push(Content::Message(text.to_owned()));
        self.output(String::new());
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

    pub fn clear(&mut self) {
        *self = Self {
            mode: self.mode,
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
        self.focus = Some((self.blocks.len(), None));
        self.push(Content::Reply(activity::Reply::new(events, self.mode)));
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
            self.push(Content::Reply(activity::Reply::live(self.mode)));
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

    pub fn finish_live(&mut self) -> &[Event] {
        let Some(id) = self.live.take() else {
            return &[];
        };
        let block = &mut self.blocks[id];
        let Content::Reply(reply) = &mut block.content else {
            unreachable!()
        };
        reply.complete(self.mode);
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
    }

    pub fn page(&mut self, down: bool) {
        self.scroll(down, self.height.saturating_sub(2).max(1));
    }

    fn activate(&mut self, id: usize, action: Action) {
        let block = &mut self.blocks[id];
        if let Content::Command(chip) = &mut block.content {
            if chip.help && action == Action::CommandDetails {
                chip.expanded = !chip.expanded;
                block.width = 0;
                self.focus = Some((id, Some(action)));
                self.reveal = Some((id, action));
            }
        } else if let Content::Reply(reply) = &mut block.content {
            reply.activate(action);
            block.width = 0;
            let heading = match action {
                Action::Thought => Action::Thought,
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
        if let Some((id, Some(Action::CommandDetails))) = self.focus {
            self.activate(id, Action::CommandDetails);
            return;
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
        let old = self.hover.and_then(|pos| self.at(pos));
        self.hover = mouse.modifiers.is_empty().then_some(pos);
        let hit = self.hover.and_then(|pos| self.at(pos));
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) if hit.is_some() => {
                self.keyboard = None;
                let target = hit.unwrap();
                self.activate(target.block, target.action);
            }
            MouseEventKind::ScrollUp if mouse.modifiers.is_empty() => self.scroll(false, 3),
            MouseEventKind::ScrollDown if mouse.modifiers.is_empty() => self.scroll(true, 3),
            _ => return old != hit,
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
    ) -> String {
        self.height = room;
        self.targets.clear();
        let mut total = banner.len();
        // Keep the live phase in the same position as its own tool group,
        // even if other command output has appeared below the running reply.
        let phase_block = active_phase.map(|_| self.live.unwrap_or(self.blocks.len()));
        let mut phase_range = None;
        let reveal = self.reveal.take();
        let mut anchor = None;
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
                let limit = if matches!(action, Action::Thought | Action::Tools) {
                    9
                } else {
                    18
                };
                let show = (next - at + 1).min(limit);
                anchor = Some((total + at, show));
            }
            total += block.rows.len();
        }
        if phase_block == Some(self.blocks.len()) {
            phase_range = Some(total..total + 1);
            total += 1;
        }
        self.max_start = total.saturating_sub(room);
        let mut start = self.top.unwrap_or(self.max_start).min(self.max_start);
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
        let frame_ink = activity::FrameInk::new(paint);
        let mut offset = 0;
        // Pin the phase only while the viewport begins inside its own live
        // details. Scrolling back to an older reply doesn't move that reply.
        let pinned = phase_range
            .as_ref()
            .is_some_and(|range| room >= 2 && start > range.start && start < range.end);
        if pinned {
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
        let end = start + room - usize::from(keep_summary);
        // None uses a normal row slice; a separate one-row block owns the
        // borrowed phase only for this paint, without invalidating layout.
        let phase_rows = active_phase.map(str::to_owned).map(|row| [row]);
        for (i, rows) in
            std::iter::once((None, banner)).chain((0..=self.blocks.len()).flat_map(|i| {
                let phase = phase_rows.as_ref().filter(|_| phase_block == Some(i));
                let rows = self
                    .blocks
                    .get(i)
                    .map(|block| (Some(i), block.rows.as_slice()));
                phase
                    .map(|row| (None, row.as_slice()))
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
                if let Some(block) = i
                    && let Some(&(_, action)) = self.blocks[block]
                        .buttons
                        .iter()
                        .find(|(line, _)| *line == index)
                {
                    let plain = markdown::clean(row);
                    let target = Target {
                        row: offset + index - start + usize::from(keep_summary),
                        begin: plain.len() - plain.trim_start_matches(' ').len(),
                        end: plain.trim_end().width(),
                        block,
                        action,
                    };
                    let key_focus = self.keyboard == Some((block, action));
                    let hot = key_focus || self.hover.is_some_and(|pos| target.contains(pos));
                    let color = if hot { "38;5;231" } else { "38;5;246" };
                    if action == Action::CommandDetails {
                        // The chip already owns its background and text styles.
                        if key_focus && paint.on {
                            painted.push_str("\x1b[4m");
                        }
                        painted.push_str(row);
                        if key_focus && paint.on {
                            painted.push_str("\x1b[24m");
                        }
                    } else if let Some(label) = row.strip_prefix("  │") {
                        painted.push_str(&frame_ink.guide("  │"));
                        painted.push_str(&paint.wrap(color, label));
                    } else {
                        painted.push_str(&paint.wrap(color, row));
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

pub(super) fn banner(
    version: &str,
    footer: &[String],
    columns: usize,
    paint: &Paint,
) -> Vec<String> {
    let muted = |s: &str| paint.wrap("38;5;249", s);
    let accent = |s: &str| paint.wrap(&format!("1;38;5;{ACCENT}"), s);
    let edge = |s: &str| paint.wrap(&format!("38;5;{ACCENT}"), s);
    let inline = |index| {
        let value: &String = footer.get(index)?;
        let value = markdown::clean(value);
        let value = value
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect::<String>();
        (!value.trim().is_empty()).then_some(value)
    };
    let title = format!("Sage {version}");
    let fields = [("model  ", inline(0)), ("folder ", inline(3))];
    let mut rows = vec![String::new()];
    // Two cells of margin, two borders, two padding cells and one free cell
    // at the right edge. Cap the box so it stays compact on large terminals.
    let max_inside = columns.saturating_sub(7).min(71);
    if max_inside >= 13 {
        let inside = fields
            .iter()
            .filter_map(|(label, value)| Some(label.width() + value.as_ref()?.width()))
            .max()
            .unwrap_or_default()
            .max(title.width())
            .min(max_inside);
        let horizontal = "─".repeat(inside + 2);
        rows.push(format!("  {}", edge(&format!("╭{horizontal}╮"))));
        let mut row = |plain: &str, styled: String| {
            let pad = " ".repeat(inside.saturating_sub(plain.width()));
            rows.push(format!("  {} {styled}{pad} {}", edge("│"), edge("│")));
        };
        let title = markdown::clip(&title, inside);
        row(title, accent(title));
        for (label, value) in fields {
            let Some(value) = value else { continue };
            let value_width = inside.saturating_sub(label.width());
            let lines = markdown::literal(&value, value_width);
            for (i, line) in lines.iter().take(2).enumerate() {
                let text = if i == 1 && lines.len() > 2 {
                    format!("{}…", markdown::clip(line, value_width - 1))
                } else {
                    line.clone()
                };
                let prefix = if i == 0 { label } else { "       " };
                row(
                    &format!("{prefix}{text}"),
                    format!("{}{text}", muted(prefix)),
                );
            }
        }
        rows.push(format!("  {}", edge(&format!("╰{horizontal}╯"))));
    } else {
        // Keep the text readable even if there is no room for side borders.
        let width = columns.saturating_sub(3);
        rows.push(format!("  {}", accent(markdown::clip(&title, width))));
        for (label, value) in fields {
            if let Some(value) = value {
                rows.push(format!(
                    "  {}",
                    muted(markdown::clip(&format!("{label}{value}"), width))
                ));
            }
        }
    }
    rows.push(String::new());
    let width = columns.saturating_sub(6);
    let mut help = String::from("    ");
    let mut used = 0;
    for (key, action) in [
        ("/", "commands"),
        ("@", "attach file"),
        ("!", "shell"),
        ("/help", "shortcuts"),
    ] {
        let len = key.len() + 1 + action.len();
        if used > 0 && used + 4 + len > width {
            break;
        }
        if used > 0 {
            help.push_str("    ");
            used += 4;
        }
        help.push_str(&format!("{} {}", accent(key), muted(action)));
        used += len;
    }
    if columns >= 18 {
        rows.push(help);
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
    fn header_is_compact_and_the_rounded_borders_align_after_wrapping() {
        let footer = [
            "muse-glimmer-1.5-30b-iq2m-dflash via muse-3060-local".into(),
            "effort max".into(),
            "permissions ask".into(),
            "~/workspace/日本語/very-long-workspace-folder".into(),
        ];
        for columns in [21, 33, 48, 100, 220] {
            for color in [false, true] {
                let screen: Vec<_> = banner("0.4.7", &footer, columns, &Paint { on: color })
                    .iter()
                    .map(|line| markdown::clean(line))
                    .collect();
                assert!(
                    screen.iter().all(|line| line.width() < columns),
                    "{screen:?}"
                );
                let top = &screen[1];
                assert!(top.starts_with("  ╭") && top.ends_with('╮'));
                let bottom = screen.iter().position(|line| line.ends_with('╯')).unwrap();
                assert!(bottom <= 7 && top.width() <= 77, "{screen:?}");
                for line in &screen[2..bottom] {
                    assert!(
                        line.starts_with("  │ ") && line.ends_with(" │"),
                        "{screen:?}"
                    );
                    assert_eq!(line.width(), top.width());
                }
                assert_eq!(top.width(), screen[bottom].width());
                let content = screen[2..bottom].join("\n");
                assert!(content.contains("Sage 0.4.7"));
                assert!(content.contains("model"));
                assert!(content.contains("folder"));
                assert!(!content.contains('◆'));
                if columns == 100 {
                    assert!(content.contains(&footer[0]) && content.contains(&footer[3]));
                }
            }
        }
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
        t.render(&[], cols, rows, &Paint { on: true }, None)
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
    fn composer_notice_gap_only_applies_while_following_a_final_notice() {
        let notice = || Listing::Field {
            label: "x".into(),
            value: "usage: !<command>".into(),
            column: 4,
            dim: false,
        };
        let mut t = Timeline::default();
        for _ in 0..15 {
            t.message("Earlier message");
        }
        t.composer_notice(notice());
        assert!(t.composer_gap());
        let shown = view(&mut t, 60, 10);
        assert!(shown.lines().last().unwrap().ends_with("usage: !<command>"));
        t.scroll(false, 3);
        assert!(!t.composer_gap());
        t.follow();
        assert!(t.composer_gap());
        t.output("A later local result".into());
        assert!(!t.composer_gap());
        t.composer_notice(notice());
        t.output(String::new());
        assert!(!t.composer_gap());
        t.composer_notice(notice());
        t.message("Next message");
        assert!(!t.composer_gap());
        let shown = view(&mut t, 64, 30);
        assert!(shown.lines().last().unwrap().trim().is_empty());
    }

    #[test]
    fn one_live_phase_stays_above_tools_without_displacing_click_targets() {
        let mut t = Timeline::default();
        t.reply(reply("previous"));
        t.record(step(0, None));
        let p = Paint { on: false };
        let thinking = t.render(&[], 48, 20, &p, Some("  ⠋  Thinking · 1s"));
        let targets = t.targets.clone();
        let spinning = t.render(&[], 48, 20, &p, Some("  ⠙  Thinking · 1s"));
        assert!(thinking.find("Thinking").unwrap() < thinking.find("1 tool · live").unwrap());
        assert_eq!(spinning, thinking.replace('⠋', "⠙"));
        assert!(t.targets == targets);
        assert!(spinning.contains("Thought for"));
        assert!(t.render(&[], 48, 20, &p, None).contains("1 tool · live"));
        let narrow = t.render(&[], 23, 2, &p, Some("  ⠋  Thinking · 1s"));
        assert!(narrow.find("Thinking").unwrap() < narrow.find("1 tool").unwrap());
        assert_eq!(t.targets[0].row, 1);
        t.record(step(0, Some(sage_core::tools::StepStatus::Ok)));
        t.finish_live();
        let done = t.render(&[], 48, 20, &p, None);
        assert!(done.contains("Used 1 tool") && !done.contains("Thinking"));
    }

    #[test]
    fn a_finished_reply_nests_tools_and_preserves_every_fold_at_small_widths() {
        for columns in [24, 48, 96] {
            let mut t = Timeline::default();
            let mut mixed = reply("first");
            mixed.insert(1, step(0, None));
            mixed.insert(2, step(0, Some(sage_core::tools::StepStatus::Ok)));
            let last = mixed.last_mut().unwrap();
            last.ts += 15_000; // Tool time must not become thinking time.
            t.reply(mixed);
            t.reply(reply("other"));
            let closed = view(&mut t, columns, 24);
            assert!(closed.contains("Thought for 1.4s") && !closed.contains("Used 1 tool"));
            assert!(!closed.contains("details") && !closed.contains("cmd-0"));
            assert!(!t.targets.iter().any(|x| x.action == Action::Tools));
            let click = MouseEventKind::Down(MouseButton::Left);
            let first_header = |t: &Timeline, action| {
                t.targets
                    .iter()
                    .find(|x| x.block == 0 && x.action == action)
                    .unwrap()
                    .row
            };
            t.mouse(hit(click, first_header(&t, Action::Thought)));
            let thought = view(&mut t, columns, 24);
            assert!(thought.contains("details first") && !thought.contains("details other"));
            assert!(thought.contains("Used 1 tool") && !thought.contains("cmd-0"));
            let child = thought
                .lines()
                .nth(first_header(&t, Action::Tools))
                .unwrap();
            assert!(markdown::clean(child).starts_with("  \u{2502} Used 1 tool"));
            t.mouse(hit(click, first_header(&t, Action::Tools)));
            let both = view(&mut t, columns, 24);
            assert!(both.contains("details first") && both.contains("cmd-0"));
            // F2 on a focused child toggles the child, not its parent.
            t.toggle_focused();
            assert!(!view(&mut t, columns, 24).contains("cmd-0"));
            t.mouse(hit(click, first_header(&t, Action::Tools)));
            let _ = view(&mut t, columns, 24);
            t.mouse(hit(click, first_header(&t, Action::Tool(0))));
            assert!(view(&mut t, columns, 24).contains("result-0"));
            t.mouse(hit(click, first_header(&t, Action::Thought)));
            let closed = view(&mut t, columns, 24);
            assert!(!closed.contains("details") && !closed.contains("Used 1 tool"));
            assert!(!closed.contains("result-0"));
            assert!(
                !t.targets
                    .iter()
                    .any(|x| matches!(x.action, Action::Tools | Action::Tool(_)))
            );
            t.toggle_focused();
            let reopened = view(&mut t, columns, 24);
            assert!(reopened.contains("details first") && reopened.contains("Used 1 tool"));
            assert!(reopened.contains("result-0") && !reopened.contains("details other"));
        }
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
        assert!(closed.contains("1 tool · live") && !closed.contains("cmd-0"));
        let click = MouseEventKind::Down(MouseButton::Left);
        assert!(t.mouse(hit(click, t.targets[0].row)));
        let opened = view(&mut t, 82, 50);
        assert!(opened.contains("Running cmd-0") && !opened.contains("Shell"));
        assert!(!opened.contains("›_") && opened.contains("│"));
        assert!(t.mouse(hit(click, t.targets[1].row)));
        let card = view(&mut t, 82, 50);
        assert!(markdown::clean(&card).contains("Running │") && !card.contains("No output"));
        t.output("status lookup".into());
        t.record(step(0, Some(StepStatus::Ok)));
        t.record(step(1, None));
        let next = view(&mut t, 82, 50);
        assert!(next.contains("result-0") && next.contains("Success"));
        assert!(next.contains("Running cmd-1") && next.contains("2 tools · live"));
        assert_eq!(next.matches("Shell").count(), 1);
        assert!(next.contains("status lookup"));
        t.record(step(1, Some(StepStatus::Surprise)));
        t.record(events.remove(0));
        let history = t.finish_live().to_vec();
        let collapsed = view(&mut t, 82, 50);
        assert!(collapsed.contains("answer done") && collapsed.contains("Thought for"));
        assert!(!collapsed.contains("Used 2 tools") && !collapsed.contains("result-0"));
        // Live focus was on a tool. After completion F2 finds its visible
        // parent first; opening it restores the card opened while live.
        t.toggle_focused();
        let finished = view(&mut t, 82, 50);
        assert_eq!(finished.matches("Used 2 tools").count(), 1);
        assert!(finished.contains("answer done") && finished.contains("result-0"));
        assert!(!finished.contains("result-1") && !finished.contains("· live"));
        let card = t
            .targets
            .iter()
            .find(|target| target.action == Action::Tool(1))
            .unwrap();
        assert!(t.mouse(hit(click, card.row)));
        let both = view(&mut t, 82, 50);
        assert!(both.contains("result-1") && both.contains("Surprise"));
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
    fn no_thought_completed_and_error_replies_keep_tools_as_a_root() {
        for status in [FinishStatus::Done, FinishStatus::Error] {
            let mut t = Timeline::default();
            let mut mixed = reply("fixture");
            if let EventKind::Model { reasoning, .. } = &mut mixed[0].kind {
                *reasoning = "   ".into();
            }
            if let EventKind::Finish { status: s, .. } = &mut mixed[1].kind {
                *s = status;
            }
            mixed.insert(1, step(0, None));
            mixed.insert(2, step(0, Some(sage_core::tools::StepStatus::Ok)));
            t.reply(mixed);
            let closed = view(&mut t, 48, 24);
            assert!(closed.contains("Used 1 tool") && !closed.contains("Thought for"));
            assert_eq!(t.targets[0].action, Action::Tools);
            t.toggle_focused();
            let opened = view(&mut t, 48, 24);
            assert!(opened.contains("cmd-0") && !opened.contains("Thought for"));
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
        assert!(markdown::clean(&view(&mut t, 72, 32)).contains("Running │"));
        assert!(t.mouse(hit(
            MouseEventKind::Down(MouseButton::Left),
            t.targets[0].row
        )));
        t.record(step(0, Some(StepStatus::Ok)));
        t.record(step(1, None));
        let folded = view(&mut t, 72, 32);
        assert!(folded.contains("2 tools · live") && !folded.contains("cmd-"));
        t.record(step(1, Some(StepStatus::Denied)));
        t.record(step(2, None));
        t.finish_live();
        let done = view(&mut t, 72, 32);
        assert!(done.contains("Used 1 tool") && !done.contains("cmd-"));
        t.toggle_focused();
        let open = view(&mut t, 72, 32);
        assert!(open.contains("result-0") && !open.contains("Running"));
        assert!(!open.contains("cmd-1") && !open.contains("cmd-2"));
        t.record(step(3, None));
        t.set_mode(ToolView::Compact);
        let compact = view(&mut t, 72, 32);
        assert!(compact.contains("1 tool · live") && !compact.contains("cmd-"));
        t.set_mode(ToolView::Full);
        let full = view(&mut t, 72, 32);
        assert!(full.contains("Running cmd-3") && full.contains("result-0"));
    }

    #[test]
    fn hovering_and_clicking_one_disclosure_never_routes_to_another() {
        let mut t = Timeline::default();
        for name in ["apple", "pear"] {
            t.message(name);
            t.reply(reply(name));
        }
        let closed = view(&mut t, 90, 35);
        assert_eq!(t.targets.len(), 2);
        let y = t.targets[0].row;
        assert!(closed.lines().nth(y).unwrap().starts_with("\x1b[38;5;246m"));
        assert!(t.mouse(hit(MouseEventKind::Moved, y)));
        let hot = view(&mut t, 90, 35);
        assert!(hot.lines().nth(y).unwrap().starts_with("\x1b[38;5;231m"));
        assert!(!t.mouse(hit(MouseEventKind::Moved, y)));
        assert!(t.mouse(hit(MouseEventKind::Moved, y + 1)));
        assert_eq!(view(&mut t, 90, 35), closed);
        t.mouse(hit(MouseEventKind::Down(MouseButton::Right), y));
        assert_eq!(view(&mut t, 90, 35), hot);
        let left = MouseEventKind::Down(MouseButton::Left);
        assert!(t.mouse(hit(left, y)));
        let first = view(&mut t, 90, 35);
        assert!(first.contains("details apple") && !first.contains("details pear"));
        assert!(t.mouse(hit(left, t.targets[1].row)));
        let both = view(&mut t, 90, 35);
        assert!(both.contains("details apple") && both.contains("details pear"));
        assert!(t.mouse(hit(left, y)));
        let second = view(&mut t, 90, 35);
        assert!(!second.contains("details apple") && second.contains("details pear"));
        assert_eq!(second.matches("answer apple").count(), 1);
    }

    #[test]
    fn keyboard_can_open_an_older_reply_without_closing_another() {
        let mut t = Timeline::default();
        for name in ["apple", "pear"] {
            t.message(name);
            t.reply(reply(name));
        }
        view(&mut t, 90, 35);
        t.next_control();
        t.toggle_focused();
        assert!(view(&mut t, 90, 35).contains("details apple"));
        t.next_control();
        t.toggle_focused();
        let both = view(&mut t, 90, 35);
        assert!(both.contains("details pear") && both.contains("details apple"));
    }
    #[test]
    fn scrolling_and_reflow_regenerate_targets_for_visible_rows_only() {
        let mut t = Timeline::default();
        for i in 0..15 {
            t.message("A long message that wraps onto several rows in a narrow pane 漢字.");
            t.reply(reply(&format!("item-{i:02}")));
        }
        let end = view(&mut t, 96, 11);
        assert!(end.contains("answer item-14") && !end.contains("answer item-00"));
        t.scroll(false, usize::MAX);
        let start = view(&mut t, 32, 13);
        assert!(start.contains("answer item-00"));
        let caption = t.targets[0].row;
        assert!(t.mouse(hit(MouseEventKind::Down(MouseButton::Left), caption)));
        let first = view(&mut t, 32, 13);
        assert!(first.contains("details item-00"));
        assert_eq!(t.targets[0].row, caption);
        t.follow();
        let bottom = view(&mut t, 90, 12);
        assert!(bottom.contains("answer item-14"));
        assert!(!bottom.contains("details item-00"));
        assert!(t.mouse(hit(
            MouseEventKind::Down(MouseButton::Left),
            t.targets.last().unwrap().row
        )));
        let open = view(&mut t, 90, 12);
        assert!(open.contains("details item-14"));
        assert!(open.lines().all(|l| markdown::clean(l).width() < 90));
    }
}
