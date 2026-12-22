//! Separate live activity and nested details once a reply has finished.
use super::{ACCENT, Paint, markdown};
use crate::{goal_line, k, pct};
use sage_core::events::{CacheVerdict, Event, EventKind, FinishStatus};
use sage_core::tools::StepStatus;
use sage_core::util::fmt_duration;
use unicode_width::UnicodeWidthStr;

pub(super) fn replies(events: &[Event]) -> Vec<&[Event]> {
    let mut result = Vec::new();
    let mut start = 0;
    for (i, event) in events.iter().enumerate() {
        match event.kind {
            EventKind::User { .. } => start = i,
            EventKind::Finish { .. } => {
                result.push(&events[start..=i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    result
}

fn count(n: usize, name: &str) -> String {
    format!("{n} {name}{}", if n == 1 { "" } else { "s" })
}

fn end(events: &[Event]) -> Option<(FinishStatus, &str, bool, &str)> {
    events.iter().rev().find_map(|e| match &e.kind {
        EventKind::Finish {
            status,
            summary,
            verified,
            evidence,
        } => Some((*status, summary.trim(), *verified, evidence.as_str())),
        _ => None,
    })
}

// Keep the verification state visible without leaking a long command out of
// the collapsed Activity. The full evidence is still rendered by details().
fn compact_evidence(evidence: &str) -> String {
    if evidence.starts_with("not checked since `") && evidence.ends_with('`') {
        "last command not checked".into()
    } else if let Some(by) = evidence.strip_prefix("verified by `")
        && let Some((_, caveat)) = by.rsplit_once('`')
    {
        format!("verified by command{caveat}")
    } else {
        evidence.into()
    }
}

fn answer(events: &[Event], width: usize, p: &Paint) -> Vec<String> {
    let mut lines = Vec::new();
    let Some((status, summary, verified, evidence)) = end(events) else {
        return lines;
    };
    // The finish summary already explains interrupted runs. Putting a separate
    // "Stopped"/"Failed" headline above it only repeats the status. Evidence is
    // still available in /details and the saved log.
    let diagnostic = events.iter().rev().find_map(|e| match &e.kind {
        EventKind::Error { message } => Some(message.trim()),
        _ => None,
    });
    let summary = if status == FinishStatus::Error && summary.is_empty() {
        diagnostic.unwrap_or("")
    } else {
        summary
    };
    let stopped = match (status, summary) {
        (FinishStatus::Stopped, "") => Some("Stopped by the user.".into()),
        (FinishStatus::Stopped, reason) => Some(reason.to_string()),
        (FinishStatus::Budget, "") => Some("Stopped: the run limit was reached.".into()),
        (FinishStatus::Budget, reason) if reason.starts_with("Stopped:") => {
            Some(reason.to_string())
        }
        (FinishStatus::Budget, reason) => Some(format!("Run limit reached: {reason}")),
        (FinishStatus::Incomplete, "") => Some("The task is incomplete.".into()),
        (FinishStatus::Incomplete, reason) => Some(format!("Incomplete: {reason}")),
        (FinishStatus::Error, "") => Some("Stopped due to an error.".into()),
        (FinishStatus::Error, reason)
            if reason
                .strip_prefix("provider returned HTTP 400: This ")
                .and_then(|message| message.split_once("K Muse window is full ("))
                .is_some_and(|(size, _)| {
                    !size.is_empty() && size.bytes().all(|b| b.is_ascii_digit())
                }) =>
        {
            Some("Context window full. Use a larger window or start a new chat.".into())
        }
        (FinishStatus::Error, reason) => Some(format!("Stopped due to an error: {reason}")),
        _ => None,
    };
    if let Some(reason) = &stopped {
        let reason = super::listing::inline(reason);
        for row in markdown::literal(&reason, width) {
            lines.push(if status == FinishStatus::Error {
                p.red(&row)
            } else {
                p.yellow(&row)
            });
        }
    }
    let warning = match status {
        FinishStatus::Done if !verified => Some("Unverified"),
        FinishStatus::Yielded
            if !verified && !evidence.is_empty() && evidence != "no changes were made" =>
        {
            Some("Unverified")
        }
        _ => None,
    };
    if let Some(head) = warning {
        let msg = if evidence.is_empty() || evidence == "no changes were made" {
            head.to_string()
        } else {
            format!("{head} · {}", compact_evidence(evidence))
        };
        for s in markdown::literal(&msg, width) {
            lines.push(p.yellow(&s));
        }
    }
    // A provider error can be followed by a Finish with exactly the same message.
    for e in events {
        if let EventKind::Error { message } = &e.kind
            && message.trim() != summary
        {
            lines.extend(markdown::literal(message, width).iter().map(|s| p.red(s)));
        }
    }
    if let Some((question, choices)) = events.iter().rev().find_map(|e| match &e.kind {
        EventKind::Question {
            question, choices, ..
        } => Some((question, choices)),
        _ => None,
    }) {
        lines.extend(markdown::render(question, width, p.on));
        for (i, choice) in choices.iter().enumerate() {
            let number = format!("{}. ", i + 1);
            let hint = if choice.hint.is_empty() {
                String::new()
            } else {
                format!(" ({})", choice.hint)
            };
            for (j, line) in markdown::render(
                &format!("{}{hint}", choice.label),
                width.saturating_sub(number.len()),
                p.on,
            )
            .into_iter()
            .enumerate()
            {
                let prefix = if j == 0 {
                    p.cyan(&number)
                } else {
                    " ".repeat(number.len())
                };
                lines.push(prefix + &line);
            }
        }
        if !choices.is_empty() {
            lines.extend(
                markdown::literal("Answer with a number or in your own words.", width)
                    .iter()
                    .map(|s| p.dim(s)),
            );
        }
    } else if stopped.is_none() {
        // Finish is the authoritative report, including for a plain Model reply.
        // Never echo that Model event as another answer or cap the answer at 40 lines.
        lines.extend(markdown::render(summary, width, p.on));
    }
    if lines.is_empty() {
        lines.push(p.dim("No response text."));
    }
    lines
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Action {
    Thought,
    Tools,
    CommandDetails,
    Tool(usize),
    Output(usize),
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ToolView {
    #[default]
    Compact,
    Full,
}

impl ToolView {
    pub fn parse(arg: &str) -> Option<Self> {
        match arg {
            "compact" => Some(Self::Compact),
            "full" => Some(Self::Full),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Full => "full",
        }
    }
}

struct Tool {
    index: usize,
    expanded: bool,
    show_all: bool,
}

pub(super) struct Reply {
    events: Vec<Event>,
    tools_open: bool,
    tools: Vec<Tool>,
    live: bool,
    thought_open: bool,
    thought_ms: Option<u64>,
}

impl Reply {
    pub fn live(mode: ToolView) -> Self {
        Self {
            events: vec![],
            tools_open: mode == ToolView::Full,
            tools: vec![],
            live: true,
            thought_open: false,
            thought_ms: None,
        }
    }

    pub fn new(events: Vec<Event>, mode: ToolView) -> Self {
        let mut reply = Self::live(mode);
        reply.events = events;
        for i in 0..reply.events.len() {
            reply.apply(i, mode);
        }
        reply.complete(mode);
        reply
    }

    pub fn events(&self) -> &[Event] {
        &self.events
    }

    pub fn record(&mut self, event: Event, mode: ToolView) -> bool {
        self.events.push(event);
        self.apply(self.events.len() - 1, mode)
    }

    // Replay and live events use the same association. Only the result pointer
    // changes when a step finishes, so an open card stays open.
    fn apply(&mut self, index: usize, mode: ToolView) -> bool {
        match &self.events[index].kind {
            EventKind::Model { reasoning, ms, .. } if !reasoning.trim().is_empty() => {
                // Model calls report their own elapsed time. Do not count
                // time spent executing tools or waiting for approval as thought.
                self.thought_ms = Some(self.thought_ms.unwrap_or_default().saturating_add(*ms));
                // Saved thought is only a disclosure once the run ends.
                return false;
            }
            EventKind::StepStart { tool, .. } | EventKind::StepEnd { tool, .. }
                if matches!(tool.as_str(), "ask" | "finish") =>
            {
                return false;
            }
            EventKind::StepStart { .. } => {}
            EventKind::StepEnd { status, .. } => {
                let pending = step_start(&self.events, index)
                    .and_then(|start| self.tools.iter().rposition(|t| t.index == start));
                if matches!(status, StepStatus::Skipped | StepStatus::Denied) {
                    if let Some(pos) = pending {
                        self.tools.remove(pos);
                    }
                    return pending.is_some();
                }
                if let Some(pos) = pending {
                    self.tools[pos].index = index;
                    return true;
                }
                // A resumed record may contain a result without its start.
            }
            EventKind::Approval { .. } | EventKind::ApprovalResolved { .. } => {
                return !self.tools.is_empty();
            }
            _ => return false,
        }
        self.tools.push(Tool {
            index,
            expanded: mode == ToolView::Full,
            show_all: mode == ToolView::Full,
        });
        true
    }

    pub fn complete(&mut self, mode: ToolView) {
        self.live = false;
        self.tools
            .retain(|t| matches!(self.events[t.index].kind, EventKind::StepEnd { .. }));
        // Compact is one collapsed heading. Full is an explicit request to
        // see tools, so reveal their parent when the live list was open.
        if mode == ToolView::Full && self.tools_open && !self.tools.is_empty() && self.nests_tools()
        {
            self.thought_open = true;
        }
    }

    fn nests_tools(&self) -> bool {
        !self.live && self.thought_ms.is_some()
    }

    pub fn set_mode(&mut self, mode: ToolView) {
        self.tools_open = mode == ToolView::Full;
        if self.tools_open && !self.tools.is_empty() && self.nests_tools() {
            self.thought_open = true;
        }
        for tool in &mut self.tools {
            tool.expanded = self.tools_open;
            tool.show_all = self.tools_open;
        }
    }

    pub fn has_heading(&self, action: Action) -> bool {
        match action {
            Action::Thought => self.nests_tools(),
            Action::Tools => !self.tools.is_empty() && (!self.nests_tools() || self.thought_open),
            _ => false,
        }
    }

    pub fn default_heading(&self) -> Option<Action> {
        [Action::Thought, Action::Tools]
            .into_iter()
            .find(|&action| self.has_heading(action))
    }

    pub fn activate(&mut self, action: Action) {
        let tools_visible = self.has_heading(Action::Tools);
        match action {
            Action::CommandDetails => (),
            Action::Thought if self.has_heading(Action::Thought) => {
                // Keep the child fold and every card state when hiding them.
                self.thought_open = !self.thought_open;
            }
            Action::Tools if tools_visible => self.tools_open = !self.tools_open,
            Action::Output(index) if tools_visible && self.tools_open => {
                if let Some(tool) = self.tools.get_mut(index).filter(|t| t.expanded) {
                    tool.show_all = !tool.show_all;
                }
            }
            Action::Tool(index) if tools_visible && self.tools_open => {
                if let Some(tool) = self.tools.get_mut(index) {
                    tool.expanded = !tool.expanded;
                }
            }
            _ => {}
        }
    }

    pub fn rows(
        &self,
        columns: usize,
        paint: &Paint,
        buttons: &mut Vec<(usize, Action)>,
    ) -> Vec<String> {
        let width = columns.saturating_sub(6).clamp(2, 88);
        let mut rows = vec![];
        let nested = self.nests_tools();
        let mut button = |rows: &mut Vec<String>, kind: Action, title: String, expanded: bool| {
            let arrow = if std::env::var_os("SAGE_CODICONS").is_some_and(|value| value == "1") {
                if expanded { "\u{eab7}" } else { "\u{eab4}" }
            } else if expanded {
                "\u{2227}"
            } else {
                "\u{2228}"
            };
            let room = columns.saturating_sub(6).min(92);
            let title = if title.width() > room {
                format!("{}…", markdown::clip(&title, room.saturating_sub(1)))
            } else {
                title
            };
            buttons.push((rows.len(), kind));
            if kind == Action::Thought || (kind == Action::Tools && !nested) {
                rows.push(format!("  {arrow}  {}", title.trim_start()));
            } else {
                rows.push(format!("{title}  {arrow}"));
            }
        };
        if !self.live
            && let Some(ms) = self.thought_ms
        {
            button(
                &mut rows,
                Action::Thought,
                format!("Thought for {}", fmt_duration(ms)),
                self.thought_open,
            );
            if self.thought_open {
                rows.push(String::new());
                let rule = FrameInk::new(paint).guide("│");
                for line in thinking_rows(&self.events, width) {
                    rows.push(format!("  {rule} {line}"));
                }
                rows.push(String::new());
            }
        }
        if self.has_heading(Action::Tools) {
            let count = count(self.tools.len(), "tool");
            let label = if self.live {
                format!("{count} · live")
            } else {
                format!("Used {count}")
            };
            let label = if nested {
                format!("  {guide} {label}", guide = '\u{2502}')
            } else {
                label
            };
            // Use the existing child guide and trailing chevron so the native
            // renderer and click target match the rest of the activity tree.
            button(&mut rows, Action::Tools, label, self.tools_open);
            if self.tools_open {
                rows.push(String::new());
                for (i, tool) in self.tools.iter().enumerate() {
                    let title = tool_title(&self.events, tool.index);
                    button(
                        &mut rows,
                        Action::Tool(i),
                        format!("  │  {title}"),
                        tool.expanded,
                    );
                    if tool.expanded {
                        let (card, more) = tool_card(&self.events, tool, width, paint);
                        rows.extend(card);
                        if more > 0 {
                            let name = if tool.show_all {
                                "Show less".into()
                            } else {
                                format!(
                                    "Show {more} more {}",
                                    if more == 1 { "line" } else { "lines" }
                                )
                            };
                            button(
                                &mut rows,
                                Action::Output(i),
                                format!("  │    {name}"),
                                tool.show_all,
                            );
                        }
                    }
                }
            }
            rows.push(String::new());
        }
        if self.live {
            return rows;
        }
        if !rows.is_empty() && rows.last().is_some_and(|last| !last.is_empty()) {
            rows.push(String::new());
        }
        rows.extend(
            answer(&self.events, width, paint)
                .into_iter()
                .map(|line| format!("    {line}")),
        );
        if !rows.is_empty() {
            rows.push(String::new());
        }
        rows
    }
}

pub(super) struct FrameInk<'a>(&'a Paint);
impl<'a> FrameInk<'a> {
    pub fn new(paint: &'a Paint) -> Self {
        Self(paint)
    }
    pub fn guide(&self, text: &str) -> String {
        self.0.wrap("38;5;239", text)
    }
    fn border(&self, text: &str) -> String {
        self.0.wrap("38;5;240", text)
    }
    fn divider(&self, text: &str) -> String {
        self.guide(text)
    }
}
pub(super) fn thinking_rows(events: &[Event], width: usize) -> Vec<String> {
    let mut rows = vec![];
    for e in events {
        if let EventKind::Model { reasoning, .. } = &e.kind
            && !reasoning.trim().is_empty()
        {
            if !rows.is_empty() {
                rows.push(String::new());
            }
            rows.extend(markdown::literal(reasoning.trim(), width));
        }
    }
    rows
}

fn step_start(events: &[Event], i: usize) -> Option<usize> {
    if matches!(events[i].kind, EventKind::StepStart { .. }) {
        return Some(i);
    }
    let EventKind::StepEnd {
        turn, idx, call_id, ..
    } = &events[i].kind
    else {
        return None;
    };
    events[..i].iter().rposition(|e| {
        matches!(&e.kind,
        EventKind::StepStart { turn:t, idx:n, call_id:id, .. } if (t,n,id) == (turn,idx,call_id))
    })
}

fn waiting(events: &[Event], i: usize) -> bool {
    events[i + 1..]
        .iter()
        .rev()
        .find_map(|e| match e.kind {
            EventKind::Approval { .. } => Some(true),
            EventKind::ApprovalResolved { .. } => Some(false),
            _ => None,
        })
        .unwrap_or(false)
}

fn tool_title(events: &[Event], i: usize) -> String {
    let (tool, active) = match &events[i].kind {
        EventKind::StepStart { tool, .. } => (tool, true),
        EventKind::StepEnd { tool, .. } => (tool, false),
        _ => unreachable!(),
    };
    let summary = match step_start(events, i).map(|pos| &events[pos].kind) {
        Some(EventKind::StepStart { summary, .. }) => markdown::clean(summary),
        _ => String::new(),
    };
    let subject = summary.split_whitespace().collect::<Vec<_>>().join(" ");
    let action = match (tool.as_str(), active) {
        ("shell", true) => "Running",
        ("shell", false) => "Ran",
        ("read", true) => "Reading",
        ("read", false) => "Read",
        ("edit", true) => "Editing",
        ("edit", false) => "Edited",
        ("write", true) => "Writing",
        ("write", false) => "Wrote",
        ("grep" | "search", true) => "Searching",
        ("grep" | "search", false) => "Searched",
        _ => tool.as_str(),
    };
    if active && waiting(events, i) {
        format!("Pending · {tool} {subject}")
    } else {
        format!("{action} {subject}")
    }
}

fn result(status: StepStatus) -> (&'static str, u8) {
    match status {
        StepStatus::Ok => ("✓ Success", 114),
        StepStatus::Surprise => ("! Surprise", 222),
        StepStatus::Error => ("× Error", 210),
        StepStatus::Running => ("… Running", 249),
        StepStatus::Denied => ("⊘ Denied", 210),
        StepStatus::Skipped => ("– Skipped", 249),
    }
}

enum ToolRow {
    Text(String, u8),
    Divider,
}

// A separator is a layout element, not a row of text. Recognize it before
// wrapping so a test runner's 70 dashes never widen a card or wrap to two rows.
// This only changes how the card is painted. The recorded output stays literal.
fn output_rows(text: &str, limit: usize) -> Vec<ToolRow> {
    let mut rows = Vec::new();
    for line in text.split('\n') {
        let trimmed = line.trim();
        if let Some(first @ ('-' | '=' | '─' | '━' | '═')) = trimmed.chars().next()
            && trimmed.chars().all(|c| c == first)
            && trimmed.width() >= 3
        {
            rows.push(ToolRow::Divider);
        } else {
            rows.extend(
                super::approval::fixed_rows(line, limit)
                    .into_iter()
                    .map(|s| ToolRow::Text(s, 252)),
            );
        }
    }
    rows
}

fn tool_frame(
    mut body: Vec<ToolRow>,
    footer: (&str, u8),
    limit: usize,
    paint: &Paint,
) -> Vec<String> {
    use ToolRow::{Divider, Text};
    let (label, color) = footer;
    let label = markdown::clip(label, limit);

    // Measure visible text before styling. Align the right edge of the
    // output, rule and status, with one column of padding inside the frame.
    let inner = body
        .iter()
        .filter_map(|row| match row {
            Text(text, _) => Some(text.trim_end().width()),
            Divider => None,
        })
        .fold(label.width(), usize::max)
        .min(limit);

    if !matches!(body.last(), Some(Divider)) {
        body.push(Divider);
    }
    let padding = " ".repeat(inner.saturating_sub(label.width()));
    body.push(Text(format!("{padding}{label}"), color));

    let ink = FrameInk::new(paint);
    let border = |s: &str| ink.border(s);
    let rail = ink.guide("  │  ");
    let edge = border("│");
    let horiz = "─".repeat(inner + 2);
    let divider = ink.divider(&"─".repeat(inner));
    let mut rows = Vec::with_capacity(body.len() + 2);
    rows.push(format!("{rail}{}", border(&format!("╭{horiz}╮"))));
    for row in body {
        match row {
            Divider => rows.push(format!("{rail}{edge} {divider} {edge}")),
            Text(text, color) => {
                let text = markdown::clip(&text, inner);
                let spaces = " ".repeat(inner.saturating_sub(text.width()));
                let painted = paint.wrap(&format!("38;5;{color}"), text);
                rows.push(format!("{rail}{edge} {painted}{spaces} {edge}"));
            }
        }
    }
    rows.push(format!("{rail}{}", border(&format!("╰{horiz}╯"))));
    rows
}

// One card per executed step. Never style output as Markdown or execute
// control codes from the command, model or result. Preserve indentation.
fn tool_card(events: &[Event], entry: &Tool, width: usize, paint: &Paint) -> (Vec<String>, usize) {
    use super::approval::operation;
    use ToolRow::{Divider, Text};
    let i = entry.index;
    let (turn, tool) = match &events[i].kind {
        EventKind::StepStart { turn, tool, .. } | EventKind::StepEnd { turn, tool, .. } => {
            (turn, tool)
        }
        _ => unreachable!(),
    };
    let limit = width.saturating_sub(4).max(2);
    let mut title = tool.clone();
    if let Some(first) = title.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    let mut body = vec![Text(title, 255)];
    if let Some(start) = step_start(events, i)
        && let EventKind::StepStart {
            summary, expect, ..
        } = &events[start].kind
    {
        body.push(Text(String::new(), 250));
        let command = operation(&events[..=start], *turn, tool, summary);
        let command = if tool == "shell" {
            command
                .strip_prefix("cmd: ")
                .map(|s| format!("$ {s}"))
                .unwrap_or(command)
        } else {
            command
        };
        for s in markdown::literal(&command, limit) {
            body.push(Text(s, 251));
        }
        if let Some(expect) = expect {
            for s in markdown::literal(&format!("Expected {expect}"), limit) {
                body.push(Text(s, 249));
            }
        }
    }
    let EventKind::StepEnd {
        status,
        observation,
        violations,
        ms,
        hidden_bytes,
        ..
    } = &events[i].kind
    else {
        let label = if waiting(events, i) {
            "Waiting for approval"
        } else {
            "Running"
        };
        return (tool_frame(body, (label, 249), limit, paint), 0);
    };
    body.push(Text(String::new(), 250));
    let text = markdown::clean(observation).replace('\r', "");
    let mut output = output_rows(text.trim_end_matches('\n'), limit);
    let more = output.len().saturating_sub(5);
    if text.trim().is_empty() {
        body.push(Text("No output".into(), 249));
    } else {
        if !entry.show_all {
            output.truncate(5);
        }
        // The visual rule already separates the rows. Skip a spacer directly
        // before it only after computing the five-line preview and remainder.
        let start = body.len();
        for row in output {
            if matches!(row, Divider)
                && body.len() > start
                && matches!(body.last(), Some(Text(s, _)) if s.is_empty())
            {
                body.pop();
            }
            body.push(row);
        }
    }
    if *hidden_bytes > 0 {
        for s in markdown::literal(
            &format!("{hidden_bytes} bytes omitted from the recorded result"),
            limit,
        ) {
            body.push(Text(s, 249));
        }
    }
    for warning in violations {
        for s in markdown::literal(warning, limit) {
            body.push(Text(s, 222));
        }
    }
    let (label, color) = result(*status);
    let duration = fmt_duration(*ms);
    let gap = if duration.width() + label.width() + 3 <= limit {
        "   "
    } else {
        " "
    };
    let stamp = format!("{duration}{gap}{label}");
    let status = if stamp.width() <= limit {
        &stamp
    } else {
        label
    };
    (tool_frame(body, (status, color), limit, paint), more)
}

/// Plain transcript for the explicit /details command.
pub(super) fn inline_block(
    events: &[Event],
    reply: usize,
    total: usize,
    width: usize,
    p: &Paint,
    verbose: bool,
) -> String {
    let room = width.saturating_sub(4).max(1);
    let accent = |s: &str| p.wrap(&format!("38;5;{ACCENT}"), s);
    let title = format!("Activity · reply {reply}/{total}");
    let mut lines = markdown::literal(&title, room)
        .into_iter()
        .map(|line| format!("  {}", accent(&line)))
        .collect::<Vec<_>>();
    let log = details(events, room.saturating_sub(2), p, verbose);
    if log.is_empty() {
        lines.push(format!("  {}", p.dim("No activity details.")));
    }
    for line in log {
        lines.push(format!("  {}{line}", accent("│ ")));
    }
    lines.join("\n")
}

/// A plain-text tool log with styling applied after wrapping. Never parse a tool
/// result or command as Markdown. V includes even successful observations.
fn details(events: &[Event], width: usize, p: &Paint, verbose: bool) -> Vec<String> {
    let mut lines = Vec::new();
    let summary = end(events).map(|(_, text, ..)| text).unwrap_or("");
    let mut pending = None;
    let mut stats = None;
    let mut push = |prefix: &str, body: &str, style: &str| {
        let n = prefix.width();
        let body = markdown::literal(body, width.saturating_sub(n));
        for (i, line) in body.iter().enumerate() {
            let lead = if i == 0 {
                prefix.to_owned()
            } else {
                " ".repeat(n)
            };
            let row = lead + line;
            lines.push(if style.is_empty() {
                row
            } else {
                p.wrap(style, &row)
            });
        }
    };
    let mut approval_shown = false;
    for (index, ev) in events.iter().enumerate() {
        match &ev.kind {
            EventKind::Model {
                turn,
                ms,
                usage,
                repairs,
                reasoning,
                content,
                ..
            } => {
                let repaired = if *repairs > 0 {
                    format!(" · {repairs} repaired")
                } else {
                    String::new()
                };
                let thinking = if usage.reasoning > 0 {
                    format!(" · {} thinking", k(usage.reasoning))
                } else {
                    String::new()
                };
                push(
                    "",
                    &format!(
                        "Turn {turn} · {} · {} in ({} cached) · {} out{thinking}{repaired}",
                        fmt_duration(*ms),
                        k(usage.prompt),
                        pct(usage.cached, usage.prompt),
                        k(usage.output),
                    ),
                    "38;5;249",
                );
                if verbose && !reasoning.trim().is_empty() {
                    push("  ", reasoning.trim(), "38;5;250");
                }
                if !content.trim().is_empty() && content.trim() != summary {
                    for row in markdown::render(content, width.saturating_sub(4), false) {
                        push("    ", &row, "");
                    }
                }
            }
            EventKind::StepStart {
                turn,
                idx,
                summary,
                expect,
                ..
            } => {
                approval_shown = false;
                pending = Some((*turn, *idx, summary, expect.as_deref()));
            }
            EventKind::StepEnd {
                turn,
                idx,
                tool,
                status,
                observation,
                violations,
                ms,
                ..
            } => {
                let (description, expected) = pending
                    .take()
                    .filter(|(t, i, ..)| (t, i) == (turn, idx))
                    .map(|(_, _, s, e)| (s.as_str(), e))
                    .unwrap_or_default();
                if (tool == "ask" || tool == "finish") && *status == StepStatus::Ok {
                    continue;
                }
                let (mark, color) = match status {
                    StepStatus::Ok => ("  ✓ ", ""),
                    StepStatus::Surprise => ("  ! ", "31"),
                    StepStatus::Error => ("  ✗ ", "31"),
                    StepStatus::Skipped => ("  – ", "2"),
                    StepStatus::Denied => ("  ⊘ ", "31"),
                    StepStatus::Running => ("  … ", "33"),
                };
                let description = if approval_shown { "" } else { description };
                let expected = expected
                    .map(|s| format!("  ⟨expect {s}⟩"))
                    .unwrap_or_default();
                let time = if *ms >= 100 {
                    format!(" · {}", fmt_duration(*ms))
                } else {
                    String::new()
                };
                push(
                    mark,
                    &format!("{tool}  {description}{expected}{time}"),
                    color,
                );
                for why in violations {
                    push("    ", why, "31");
                }
                if verbose || !matches!(status, StepStatus::Ok | StepStatus::Skipped) {
                    push("    │ ", observation, "38;5;249");
                }
            }
            EventKind::Note { text, .. } => push("  ◦ ", text, "33"),
            EventKind::Retry {
                attempt,
                wait_ms,
                reason,
                ..
            } => push(
                "  ◦ ",
                &format!("Retry {attempt} in {} · {reason}", fmt_duration(*wait_ms)),
                "33",
            ),
            EventKind::Watch { name, detail, .. } => push(
                "  ◦ ",
                &format!(
                    "Check {name} · {}",
                    if detail.is_empty() { "passing" } else { detail }
                ),
                "",
            ),
            EventKind::Cache {
                verdict: CacheVerdict::Bust,
                ..
            } => push("  ◦ ", "Prompt prefix changed. Cache restarted.", "33"),
            EventKind::Effort {
                from, to, reason, ..
            } => push("  ◦ ", &format!("Effort {from} → {to} ({reason})"), "33"),
            EventKind::Decay {
                messages,
                dropped_tokens,
                reason,
                ..
            } => push(
                "  ◦ ",
                &format!("Trimmed {messages} messages · {dropped_tokens} tokens ({reason})"),
                "2",
            ),
            EventKind::Goal {
                state,
                text,
                detail,
            } => push("  ◎ ", &goal_line(*state, text, detail), "36"),
            EventKind::Approval {
                tool,
                summary,
                reason,
                turn,
                ..
            } => {
                let operation = super::approval::operation(&events[..index], *turn, tool, summary);
                push("  ? ", &format!("{tool} ({reason})"), "33");
                push("    ", &operation, "");
                approval_shown = true;
            }
            EventKind::ApprovalResolved { allow, .. } => {
                push("    ", if *allow { "Approved" } else { "Denied" }, "2")
            }
            EventKind::Error { message } => push("  ✗ ", message, "31"),
            EventKind::Stats { stats: now } => stats = Some(now),
            EventKind::Finish { evidence, .. } if !evidence.is_empty() => {
                push("  ", evidence, "38;5;249")
            }
            _ => {}
        }
    }
    if let Some(s) = stats {
        let cost = if s.priced || s.cost > 0.0 {
            let qualifier = if s.unpriced_usage { "partial " } else { "" };
            format!(" · {qualifier}${:.4}", s.cost)
        } else {
            String::new()
        };
        let estimate = if s.estimated_usage {
            " · includes estimates"
        } else {
            ""
        };
        push(
            "",
            &format!(
                "Session · {} · {} · {} in ({} cached) · {} out{cost}{estimate}",
                fmt_duration(s.elapsed_ms),
                count(s.turns as usize, "turn"),
                k(s.prompt_tokens),
                pct(s.cached_tokens, s.prompt_tokens),
                k(s.output_tokens)
            ),
            "38;5;249",
        );
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(text: &str) -> Event {
        Event {
            seq: 1,
            ts: 1,
            kind: EventKind::Note {
                turn: 1,
                kind: "test".into(),
                text: text.into(),
            },
        }
    }

    #[test]
    fn interruptions_have_one_status_reason_in_the_appropriate_color() {
        let p = Paint { on: true };
        let scenarios = [
            (
                FinishStatus::Stopped,
                "Stopped by the user.",
                "Stopped by the user.",
            ),
            (
                FinishStatus::Budget,
                "Stopped: the time budget was reached.",
                "Stopped: the time budget was reached.",
            ),
            (
                FinishStatus::Incomplete,
                "The model did not return a valid result.",
                "Incomplete: The model did not return a valid result.",
            ),
            (
                FinishStatus::Error,
                "provider returned HTTP 400: This 3K Muse window is full (3,084 prompt tokens, including Sage instructions and tools). Start a new chat, shorten your message, or reopen the shortcut with a larger window.",
                "Context window full. Use a larger window or start a new chat.",
            ),
            (
                FinishStatus::Error,
                "Connection refused.",
                "Stopped due to an error: Connection refused.",
            ),
            (
                FinishStatus::Error,
                "",
                "Stopped due to an error: Connection refused.",
            ),
        ];
        for (status, summary, expected) in scenarios {
            let mut events = Vec::new();
            if status == FinishStatus::Error {
                events.push(Event {
                    seq: 1,
                    ts: 1,
                    kind: EventKind::Error {
                        message: if summary.is_empty() {
                            "Connection refused."
                        } else {
                            summary
                        }
                        .into(),
                    },
                });
            }
            events.push(Event {
                seq: 2,
                ts: 2,
                kind: EventKind::Finish {
                    status,
                    summary: summary.into(),
                    verified: true,
                    evidence: "verified by `a different command`".into(),
                },
            });
            let expected = if status == FinishStatus::Error {
                p.red(expected)
            } else {
                p.yellow(expected)
            };
            assert_eq!(answer(&events, 80, &p), [expected]);
            assert!(
                markdown::clean(&inline_block(&events, 1, 1, 80, &p, false))
                    .contains("verified by `a different command`")
            );
        }
    }

    #[test]
    fn collapsed_evidence_keeps_specific_warnings_and_caveats_without_reprinting_shell() {
        assert_eq!(
            compact_evidence("not checked since `long command`"),
            "last command not checked"
        );
        assert_eq!(
            compact_evidence("verified by `cmd` (partial view)"),
            "verified by command (partial view)"
        );
        assert_eq!(
            compact_evidence("watch test has no passing result"),
            "watch test has no passing result"
        );
    }

    #[test]
    fn status_and_divider_end_at_the_last_visible_column_of_output() {
        let paint = Paint { on: true };
        for output in [
            "test_division (test_math.MathTests.test_division) ... ok",
            "漢字 test results ... ok",
        ] {
            let mut rows = vec![ToolRow::Text("$ run".into(), 251)];
            rows.extend(output_rows(&format!("{output}  \n{}", "-".repeat(70)), 84));
            let lines = tool_frame(rows, ("1.5s   ✓ Success", 114), 84, &paint);
            assert!(!lines.iter().any(|line| line.contains("48;5;")));
            let lines: Vec<_> = lines.iter().map(|line| markdown::clean(line)).collect();
            assert!(lines.iter().all(|line| line.width() == 9 + output.width()));
            assert_eq!(lines.len(), 6);
            assert!(lines[2].ends_with("ok │"));
            assert!(lines[3].ends_with(&format!("{} │", "─".repeat(output.width()))));
            assert!(lines[4].ends_with("1.5s   ✓ Success │"));
        }
    }

    #[test]
    fn divider_paint_matches_running_and_does_not_change_arguments_or_wrap() {
        let rows = output_rows(&format!("--foo --- bar\n{}", "-".repeat(70)), 24);
        assert!(
            matches!(rows.as_slice(), [ToolRow::Text(s, _), ToolRow::Divider] if s == "--foo --- bar")
        );
        let paint = Paint { on: true };
        let running = tool_frame(
            vec![ToolRow::Text("a".repeat(16), 251)],
            ("… Running", 249),
            24,
            &paint,
        );
        let done = tool_frame(rows, ("1.5s   ✓ Success", 114), 24, &paint);
        assert_eq!(running[running.len() - 3], done[done.len() - 3]);
    }

    #[test]
    fn only_visible_output_sizes_the_card_and_long_output_reflows() {
        let events = [Event {
            seq: 1,
            ts: 500,
            kind: EventKind::StepEnd {
                turn: 1,
                idx: 0,
                call_id: "one".into(),
                tool: "shell".into(),
                status: StepStatus::Ok,
                observation: format!("1\n2\n3\n4\n5\n{}", "漢字".repeat(20)),
                ms: 500,
                hidden_bytes: 0,
                violations: vec![],
                explicit: false,
                change: None,
            },
        }];
        let paint = Paint { on: false };
        let mut tool = Tool {
            index: 0,
            expanded: true,
            show_all: false,
        };
        let (short, more) = tool_card(&events, &tool, 88, &paint);
        assert_eq!(more, 1);
        assert!(
            short
                .iter()
                .all(|row| row.width() == 9 + "0.5s   ✓ Success".width())
        );
        assert!(short[short.len() - 3].contains("────"));
        assert!(short[short.len() - 2].contains("0.5s   ✓ Success"));
        tool.show_all = true;
        for width in [18, 38, 88] {
            let (full, _) = tool_card(&events, &tool, width, &paint);
            let text: String = full
                .iter()
                .flat_map(|r| r.chars())
                .filter(|c| matches!(c, '漢' | '字'))
                .collect();
            assert_eq!(text, "漢字".repeat(20));
            assert!(
                full.iter()
                    .all(|row| row.width() == full[0].width() && row.width() <= width + 5)
            );
            let status = &full[full.len() - 2];
            assert!(status.contains("0.5s") && status.contains("✓ Success"));
        }
    }

    #[test]
    fn cards_use_exact_results_and_exclude_nonexecutions_and_notices() {
        let mut events = vec![note("a notice")];
        for (i, (tool, status)) in [
            ("shell", StepStatus::Surprise),
            ("shell", StepStatus::Ok),
            ("read", StepStatus::Denied),
            ("edit", StepStatus::Skipped),
            ("finish", StepStatus::Ok),
            ("ask", StepStatus::Ok),
        ]
        .into_iter()
        .enumerate()
        {
            let idx = i as u32;
            events.push(Event {
                seq: i as u64 * 2 + 2,
                ts: 0,
                kind: EventKind::StepStart {
                    turn: 1,
                    idx,
                    call_id: i.to_string(),
                    tool: tool.into(),
                    summary: format!("command-{i}"),
                    expect: None,
                },
            });
            events.push(Event {
                seq: i as u64 * 2 + 3,
                ts: 50,
                kind: EventKind::StepEnd {
                    turn: 1,
                    idx,
                    call_id: i.to_string(),
                    tool: tool.into(),
                    status,
                    observation: format!("row-{i}\n  漢字\x1b[2J\n{}", "output\n".repeat(90)),
                    ms: 400,
                    hidden_bytes: 0,
                    violations: vec![],
                    explicit: true,
                    change: None,
                },
            });
        }
        let p = Paint { on: true };
        for width in [24, 48, 96, 150] {
            let mut r = Reply::new(events.clone(), ToolView::Compact);
            let render = |r: &Reply| {
                let rows = r.rows(width, &p, &mut vec![]);
                assert!(rows.iter().all(|l| markdown::clean(l).width() < width));
                assert!(!rows.join("\n").contains("\x1b[2J"));
                rows.iter()
                    .map(|l| markdown::clean(l))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            assert!(render(&r).contains("Used 2 tools") && !render(&r).contains("Ran"));
            r.activate(Action::Tools);
            let list = render(&r);
            assert_eq!(list.matches("Ran ").count(), 2);
            assert!(
                !list.contains("row-0") && !list.contains("notice") && !list.contains("Surprise")
            );
            r.activate(Action::Tool(0));
            let one = render(&r);
            assert!(one.contains("Surprise") && one.contains("row-0") && !one.contains("row-1"));
            r.activate(Action::Tool(1));
            let preview = render(&r);
            assert!(preview.matches("output").count() < 180);
            assert!(preview.contains("Show "));
            r.activate(Action::Output(0));
            r.activate(Action::Output(1));
            let both = render(&r);
            assert!(both.contains("Success") && both.contains("Surprise"));
            assert_eq!(both.matches("output").count(), 180);
            assert_eq!(render(&Reply::new(events.clone(), ToolView::Full)), both);
            r.set_mode(ToolView::Compact);
            assert_eq!(
                render(&r),
                render(&Reply::new(events.clone(), ToolView::Compact))
            );
        }
        let historical = inline_block(&events, 1, 3, 80, &p, false);
        assert!(historical.contains("Activity · reply 1/3") && historical.contains("a notice"));
    }
}
