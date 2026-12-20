//! The same layout pass produces both the visible transcript and its click targets.
//! Rows in terminal scrollback cannot receive input, so keep the viewport in Sage.
use super::activity::{Action, ToolView};
use super::listing::Listing;
use super::{ACCENT, Paint, activity, markdown, sent_rows};
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use sage_core::events::Event;
use unicode_width::UnicodeWidthStr;

enum Content {
    Message(String),
    Output(String),
    ListRow(Listing),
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
            Content::ListRow(row) => row.rows(columns, paint),
            Content::Reply(reply) => reply.rows(columns, paint, &mut self.buttons),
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
    end: usize,
    block: usize,
    action: Action,
}

impl Target {
    fn contains(&self, pos: (usize, usize)) -> bool {
        self.row == pos.0 && pos.1 < self.end
    }
}

#[derive(Default)]
pub(super) struct Timeline {
    blocks: Vec<Block>,
    // Other commands may print below a running reply.
    live: Option<usize>,
    pub mode: ToolView,
    // None follows new output. While reading, keep the same first row.
    top: Option<usize>,
    start: usize,
    max_start: usize,
    height: usize,
    targets: Vec<Target>,
    hover: Option<(usize, usize)>,
    focus: Option<usize>,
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

    pub fn message(&mut self, text: &str) {
        self.follow();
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

    pub fn reply(&mut self, events: Vec<Event>) {
        self.focus = Some(self.blocks.len());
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
        self.focus = Some(id);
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
        reply.complete();
        block.width = 0;
        self.focus = Some(id);
        self.targets.retain(|t| t.block != id);
        reply.events()
    }

    pub fn follow(&mut self) {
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
        if let Content::Reply(reply) = &mut block.content {
            reply.activate(action);
            block.width = 0;
            self.focus = Some(id);
            self.reveal = match action {
                Action::Output(i) => Some((id, Action::Tool(i))),
                _ => Some((id, action)),
            };
        }
    }

    pub fn toggle_focused(&mut self) {
        if let Some(id) = self.focus {
            self.activate(id, Action::Toggle);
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
        spinner: Option<char>,
    ) -> String {
        self.height = room;
        self.targets.clear();
        let mut total = banner.len();
        let reveal = self.reveal.take();
        let mut anchor = None;
        for (i, block) in self.blocks.iter_mut().enumerate() {
            block.layout(columns, paint);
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
                let show = if action == Action::Toggle {
                    block.rows.len().min(9)
                } else {
                    (next - at + 1).min(18)
                };
                anchor = Some((total + at, show));
            }
            total += block.rows.len();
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
        let mut offset = 0;
        for (i, rows) in std::iter::once((None, banner)).chain(
            self.blocks
                .iter()
                .enumerate()
                .map(|(i, b)| (Some(i), b.rows.as_slice())),
        ) {
            if offset >= start + room {
                break;
            }
            let first = start.saturating_sub(offset).min(rows.len());
            let end = (start + room - offset).min(rows.len());
            for (relative, row) in rows[first..end].iter().enumerate() {
                let index = first + relative;
                if let Some(block) = i
                    && let Some(&(_, action)) = self.blocks[block]
                        .buttons
                        .iter()
                        .find(|(line, _)| *line == index)
                {
                    let target = Target {
                        row: offset + index - start,
                        end: row.width() + 2,
                        block,
                        action,
                    };
                    let hot = self.hover.is_some_and(|pos| target.contains(pos));
                    let color = if hot { "38;5;231" } else { "38;5;246" };
                    // Reuse the status spinner in the live tool summary. Only
                    // change the painted glyph, not the cached tool layout.
                    let frame =
                        spinner.filter(|_| self.live == Some(block) && action == Action::Toggle);
                    let animated = frame
                        .zip(row.strip_prefix("  …"))
                        .map(|(frame, label)| format!("  {frame}{label}"));
                    let row = animated.as_deref().unwrap_or(row);
                    if let Some(label) = row.strip_prefix("  │") {
                        painted.push_str(&paint.wrap("38;5;239", "  │"));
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
    fn repaint_only_swaps_the_live_summary_glyph() {
        let mut t = Timeline::default();
        t.reply(reply("previous"));
        t.record(step(0, None));
        let p = Paint { on: false };
        let thinking = t.render(&[], 48, 20, &p, Some('⠋'));
        let targets = t.targets.clone();
        let spinning = t.render(&[], 48, 20, &p, Some('⠙'));
        assert!(thinking.contains("⠋  1 tool · live"));
        assert_eq!(spinning, thinking.replace('⠋', "⠙"));
        assert!(t.targets == targets);
        assert!(spinning.contains("✓  Thought for"));
        assert!(t.render(&[], 48, 20, &p, None).contains("…  1 tool · live"));
        t.record(step(0, Some(sage_core::tools::StepStatus::Ok)));
        t.finish_live();
        let done = t.render(&[], 48, 20, &p, Some('⠋'));
        assert!(done.contains("Used 1 tool") && !done.contains('⠋'));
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
        let finished = view(&mut t, 82, 50);
        assert_eq!(finished.matches("Used 2 tools").count(), 1);
        assert!(finished.contains("answer done") && finished.contains("result-0"));
        assert!(!finished.contains("result-1") && !finished.contains("· live"));
        assert!(t.mouse(hit(click, t.targets[2].row)));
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
