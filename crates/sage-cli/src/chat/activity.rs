//! One reply on screen: its tool list, the answer and the verdict under it.
use super::approval::{fixed_rows, operation};
use super::theme::{self, Tone};
use super::{ACCENT, Paint, markdown};
use crate::{goal_line, k, pct};
use sage_core::diff::FileChange;
use sage_core::events::{CacheVerdict, Event, EventKind, FinishStatus};
use sage_core::provider::fault::Fault;
use sage_core::tools::StepStatus;
use sage_core::util::fmt_duration;
use sage_core::watches::{WatchChange, WatchState};
use std::collections::BTreeMap;
use std::ops::Range;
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

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Checked {
        partial: bool,
    },
    /// The checks that fail on the files as they are now, by their commands.
    Failed(Vec<String>),
    NotChecked(String),
}

fn changes_a_file(event: &Event) -> bool {
    matches!(
        event.kind,
        EventKind::StepEnd {
            change: Some(_),
            ..
        }
    )
}

/// The commands of the checks that failed when they last ran, unless a file has
/// changed since then.
fn failing_checks(events: &[Event]) -> Vec<String> {
    let mut states = BTreeMap::new();
    for event in events {
        match &event.kind {
            EventKind::Watch {
                name, cmd, state, ..
            } => {
                states.insert(name.as_str(), (cmd, *state));
            }
            _ if changes_a_file(event) => states.clear(),
            _ => {}
        }
    }
    states
        .into_values()
        .filter(|(_, state)| *state == WatchState::Fail)
        .map(|(cmd, _)| one_row(cmd))
        .collect()
}

/// Only what the harness itself established is called checked. Nothing is said
/// where there was nothing to check.
fn verdict(events: &[Event]) -> Option<Verdict> {
    let (status, _, verified, evidence) = end(events)?;
    let answered = matches!(status, FinishStatus::Done | FinishStatus::Yielded);
    if !answered && !events.iter().any(changes_a_file) {
        return None;
    }
    if verified {
        return evidence
            .starts_with("verified by ")
            .then(|| Verdict::Checked {
                partial: evidence.contains("too large to see"),
            });
    }
    let failing = failing_checks(events);
    if !failing.is_empty() && events.iter().any(changes_a_file) {
        return Some(Verdict::Failed(failing));
    }
    let unchanged = evidence.is_empty() || evidence.starts_with("no changes were made");
    if status == FinishStatus::Yielded && unchanged {
        return None;
    }
    Some(Verdict::NotChecked(if unchanged {
        String::new()
    } else {
        reason(evidence)
    }))
}

// Keep the reason visible without leaking a long command into the reply. The
// full evidence is still rendered by details().
fn reason(evidence: &str) -> String {
    let text = evidence.strip_prefix("unverified: ").unwrap_or(evidence);
    match text.strip_prefix("not checked since ") {
        Some(change) if change.starts_with('`') => {
            "nothing was checked after the last command".into()
        }
        Some(change) => format!("nothing was checked after {change}"),
        None => super::listing::inline(text),
    }
}

fn clock(ms: u64) -> String {
    if (950..59_500).contains(&ms) {
        format!("{}s", (ms + 500) / 1000)
    } else {
        fmt_duration(ms)
    }
}

fn money(usd: f64) -> Option<String> {
    if usd <= 0.0 {
        None
    } else if usd < 0.0001 {
        Some("<$0.0001".into())
    } else if usd < 0.000_95 {
        Some(format!("${usd:.4}"))
    } else if usd < 0.995 {
        Some(format!("${usd:.3}"))
    } else {
        Some(format!("${usd:.2}"))
    }
}

/// Time, cache hits and cost of this reply alone.
fn stats(events: &[Event]) -> Vec<String> {
    let (mut prompt, mut cached, mut cost, mut calls) = (0, 0, None::<f64>, 0);
    for event in events {
        if let EventKind::Model {
            usage, cost: price, ..
        } = &event.kind
        {
            calls += 1;
            prompt += usage.prompt;
            cached += usage.cached;
            if let Some(price) = price {
                *cost.get_or_insert(0.0) += price;
            }
        }
    }
    let finish = events
        .iter()
        .rev()
        .find(|e| matches!(e.kind, EventKind::Finish { .. }));
    let Some(finish) = finish.filter(|_| calls > 0) else {
        return Vec::new();
    };
    let first = events
        .iter()
        .find(|e| matches!(e.kind, EventKind::User { .. }))
        .or(events.first());
    let elapsed = finish.ts.saturating_sub(first.map_or(finish.ts, |e| e.ts));
    let mut parts = vec![clock(elapsed)];
    if prompt > 0 {
        parts.push(format!("{} cached", pct(cached, prompt)));
    }
    parts.extend(cost.and_then(money));
    parts
}

/// The line under the answer: whether it was checked, then what it took.
fn verdict_rows(events: &[Event], width: usize, p: &Paint) -> Vec<String> {
    let (text, tone) = match verdict(events) {
        Some(Verdict::Failed(commands)) => {
            let what = if commands.len() == 1 {
                "check failed"
            } else {
                "checks failed"
            };
            (format!("! {what}: {}", commands.join(", ")), theme::AMBER)
        }
        Some(Verdict::Checked { partial: false }) => ("✓ checked".to_owned(), theme::SAGE),
        Some(Verdict::Checked { partial: true }) => {
            ("✓ checked (partial view)".to_owned(), theme::SAGE)
        }
        Some(Verdict::NotChecked(why)) if why.is_empty() => {
            ("! not checked".to_owned(), theme::AMBER)
        }
        Some(Verdict::NotChecked(why)) => (format!("! not checked: {why}"), theme::AMBER),
        None => (String::new(), theme::DIM),
    };
    let stats = stats(events).join(" · ");
    let joint = if text.is_empty() || stats.is_empty() {
        ""
    } else {
        " · "
    };
    if text.width() + joint.width() + stats.width() <= width {
        if text.is_empty() && stats.is_empty() {
            return Vec::new();
        }
        return vec![format!(
            "{}{}",
            theme::tint(p, tone, &text),
            theme::tint(p, theme::DIM, &format!("{joint}{stats}"))
        )];
    }
    let mut rows: Vec<String> = markdown::literal(&text, width)
        .iter()
        .map(|row| theme::tint(p, tone, row))
        .collect();
    rows.extend(
        markdown::literal(&stats, width)
            .iter()
            .map(|row| theme::tint(p, theme::DIM, row)),
    );
    rows
}

/// An error of the provider in plain words: what happened, what the provider
/// said about it, and what to do now.
struct Trouble {
    what: String,
    said: String,
    next: &'static str,
}

fn trouble(error: &str) -> Option<Trouble> {
    if let Some(rest) = error.strip_prefix("network error: ") {
        return Some(Trouble {
            what: match host(rest) {
                Some(host) => format!("Sage cannot reach {host}"),
                None => "The connection to the provider failed".into(),
            },
            said: if host(rest).is_some() {
                String::new()
            } else {
                rest.to_owned()
            },
            next: "Check that you are online and that the provider's server is running. Then send your message again.",
        });
    }
    let (status, fault, said) = Fault::in_text(error)?;
    let free_model = said.contains(":free");
    let free_limit = said.contains("free-models");
    let said = match said.strip_prefix("no details from ") {
        Some(address) => format!("The address is {address}. It gave no details."),
        // A busy model says no more than that it is busy.
        None if fault == Fault::Busy => String::new(),
        None => said.to_owned(),
    };
    let (what, next) = match status {
        _ if said.contains(" has moved to ") => (
            "The provider's address has moved",
            "Add the new address with /connect <url> <model>.",
        ),
        404 if fault == Fault::Other => (
            "The provider does not know this model or address",
            "/model picks another model. /connect <url> <model> sets the address.",
        ),
        405 => (
            "This address does not take chat requests",
            "Check that it starts with https:// and ends the way your provider says, often in /v1. Then add it again with /connect <url> <model>.",
        ),
        _ => match fault {
            Fault::Busy => (
                "This model is busy",
                if free_model {
                    "Try another one with /model, or let OpenRouter choose with /model openrouter/free."
                } else {
                    "Try another one with /model, or send your message again in a moment."
                },
            ),
            Fault::RateLimit => (
                "Rate limit reached",
                "Send your message again in a minute, or try another model with /model.",
            ),
            Fault::DailyLimit => (
                "Daily limit reached",
                if free_limit {
                    "Use a paid model with /model, or another provider with /provider."
                } else {
                    "Try another model with /model, or another provider with /provider."
                },
            ),
            Fault::Credit => (
                "No credit left with this provider",
                "Add credit on the provider's website, or switch with /provider.",
            ),
            Fault::SpendLimit => (
                "Spending limit reached",
                "Raise the limit on the provider's website, or switch with /provider.",
            ),
            Fault::Key => (
                "The provider did not accept the API key",
                "/connect <provider> stores a new key.",
            ),
            Fault::Denied => (
                "This API key has no access to the model",
                "Check the key's permissions on the provider's website, or try another model with /model.",
            ),
            Fault::Region => (
                "The provider is not available in this region",
                "Switch to another provider with /provider.",
            ),
            Fault::Filtered => (
                "The provider's content filter blocked this request",
                "Rephrase your message, or try another model with /model.",
            ),
            Fault::TooLong => (
                "The conversation is too long for this model",
                "Start a new session with /new, or try a model with a larger context with /model.",
            ),
            Fault::Model => (
                "This model is not available",
                "Try another one with /model.",
            ),
            Fault::Timeout => (
                "The provider took too long to answer",
                "Send your message again, or try another model with /model.",
            ),
            Fault::Server => (
                "The provider has a server problem",
                "Send your message again in a moment, or switch with /provider.",
            ),
            Fault::Rejected => (
                "The provider rejected the request",
                "Try another model with /model. If it goes on, start a new session with /new.",
            ),
            Fault::Other => return None,
        },
    };
    Some(Trouble {
        what: format!("{what} (HTTP {status})"),
        said,
        next,
    })
}

/// The server in the text of a connection that never came to be.
fn host(error: &str) -> Option<&str> {
    let url = error.split_once("error sending request for url (")?.1;
    let rest = url.split_once("://")?.1;
    rest.split(['/', ')'])
        .next()
        .filter(|host| !host.is_empty())
}

/// Why a request is being sent again, in a few words.
pub(super) fn retry_reason(error: &str) -> String {
    if let Some(rest) = error.strip_prefix("network error: ") {
        return match host(rest) {
            Some(host) => format!("cannot reach {host}"),
            None if rest.starts_with("no answer") || rest.starts_with("no data") => {
                "the provider has gone quiet".into()
            }
            None => "the connection dropped".into(),
        };
    }
    match Fault::in_text(error) {
        Some((_, Fault::Busy, _)) => "this model is busy".into(),
        Some((_, Fault::RateLimit, _)) => "rate limit reached".into(),
        Some((_, Fault::DailyLimit, _)) => "daily limit reached".into(),
        Some((_, Fault::Timeout, _)) => "the provider took too long".into(),
        Some((status, ..)) => format!("the provider has a problem (HTTP {status})"),
        None => "the reply was cut off".into(),
    }
}

/// Commands in a hint stand out from the words around them.
fn hint_text(row: &str, p: &Paint) -> String {
    let mut out = String::new();
    let mut command = false;
    for word in row.split_inclusive(' ') {
        command = word.starts_with('/') && word.len() > 2 && !word.starts_with("/v1")
            || command && (word.starts_with('<') || word.starts_with("openrouter/"));
        let tone = if command { theme::SAGE } else { theme::MUTED };
        out.push_str(&theme::tint(p, tone, word));
    }
    out
}

fn answer(events: &[Event], width: usize, p: &Paint) -> Vec<String> {
    let mut lines = Vec::new();
    let Some((status, summary, ..)) = end(events) else {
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
            if Fault::in_text(reason)
                .filter(|(status, ..)| *status == 400)
                .and_then(|(.., said)| said.strip_prefix("This "))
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
    // A full window is said in Sage's own words, whatever the provider calls it.
    let full = stopped
        .as_deref()
        .is_some_and(|text| text.starts_with("Context window full."));
    let trouble = trouble(summary).filter(|_| status == FinishStatus::Error && !full);
    if let Some(trouble) = &trouble {
        let mut add = |text: &str, paint: &dyn Fn(&str) -> String| {
            let text = super::listing::inline(text);
            lines.extend(markdown::literal(&text, width).iter().map(|row| paint(row)));
        };
        add(&trouble.what, &|row| theme::tint(p, theme::RED, row));
        add(&trouble.said, &|row| theme::tint(p, theme::BODY, row));
        add(trouble.next, &|row| hint_text(row, p));
    } else if let Some(reason) = &stopped {
        let reason = super::listing::inline(reason);
        let tone = if status == FinishStatus::Error {
            theme::RED
        } else {
            theme::AMBER
        };
        for row in markdown::literal(&reason, width) {
            lines.push(theme::tint(p, tone, &row));
        }
    }
    // A provider error can be followed by a Finish with exactly the same message.
    for e in events {
        if let EventKind::Error { message } = &e.kind
            && message.trim() != summary
        {
            lines.extend(
                markdown::literal(message, width)
                    .iter()
                    .map(|s| theme::tint(p, theme::RED, s)),
            );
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
                    theme::tint(p, theme::SAGE, &number)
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
                    .map(|s| theme::tint(p, theme::DIM, s)),
            );
        }
    } else if stopped.is_none() {
        // Finish is the authoritative report, including for a plain Model reply.
        // Never echo that Model event as another answer or cap the answer at 40 lines.
        lines.extend(markdown::render(summary, width, p.on));
    }
    if lines.is_empty() {
        lines.push(theme::tint(p, theme::DIM, "No response text."));
    }
    lines
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Action {
    Thoughts,
    Tools,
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
    /// The step's latest event, or the check that Sage ran by itself.
    index: usize,
    expanded: bool,
    show_all: bool,
}

pub(super) struct Reply {
    events: Vec<Event>,
    /// Whether the model's thoughts have a heading here, and whether it is open.
    thoughts: bool,
    thoughts_open: bool,
    /// What the model is thinking now. It has an event only when the turn is over.
    thinking: String,
    tools_open: bool,
    tools: Vec<Tool>,
    live: bool,
}

impl Reply {
    pub fn live(mode: ToolView) -> Self {
        Self {
            events: vec![],
            thoughts: false,
            thoughts_open: false,
            thinking: String::new(),
            tools_open: mode == ToolView::Full,
            tools: vec![],
            live: true,
        }
    }

    pub fn new(events: Vec<Event>, mode: ToolView) -> Self {
        let mut reply = Self::live(mode);
        reply.events = events;
        for i in 0..reply.events.len() {
            reply.apply(i, mode);
        }
        reply.complete();
        reply
    }

    pub fn with_thoughts(mut self, shown: bool) -> Self {
        self.show_thoughts(shown);
        self
    }

    pub fn show_thoughts(&mut self, shown: bool) {
        self.thoughts = shown;
        self.thoughts_open &= shown;
    }

    /// More of what the model is thinking now, and whether that shows.
    pub fn think(&mut self, text: &str) -> bool {
        self.thinking.push_str(text);
        self.thoughts_open
    }

    /// Whether the line that says the model is thinking opens what it thinks:
    /// until its first thought is over, that has no heading of its own.
    pub fn opens_from_phase(&self) -> bool {
        self.thoughts && !self.thinking.trim().is_empty() && thoughts(&self.events).next().is_none()
    }

    pub fn events(&self) -> &[Event] {
        &self.events
    }

    pub fn record(&mut self, event: Event, mode: ToolView) -> bool {
        self.events.push(event);
        self.apply(self.events.len() - 1, mode)
    }

    // Replay and live events use the same association. Only the result pointer
    // changes when a step finishes, so an open row stays open.
    fn apply(&mut self, index: usize, mode: ToolView) -> bool {
        match &self.events[index].kind {
            EventKind::StepStart { tool, .. } | EventKind::StepEnd { tool, .. }
                if matches!(tool.as_str(), "ask" | "finish") =>
            {
                return false;
            }
            EventKind::StepStart { .. } => {}
            EventKind::StepEnd { status, .. } => {
                let pending = step_start(&self.events, index)
                    .and_then(|start| self.tools.iter().rposition(|t| t.index == start));
                if *status == StepStatus::Skipped {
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
            // A check seen while a step runs labels that step. One that Sage ran
            // by itself gets a row of its own.
            EventKind::Watch { .. } => {
                if self
                    .tools
                    .iter()
                    .any(|t| matches!(self.events[t.index].kind, EventKind::StepStart { .. }))
                {
                    return true;
                }
            }
            EventKind::Approval { .. } | EventKind::ApprovalResolved { .. } => {
                return !self.tools.is_empty();
            }
            // A turn or an attempt begins again from nothing.
            EventKind::TurnStart { .. } | EventKind::Retry { .. } => {
                let shown = self.thoughts_open && !self.thinking.is_empty();
                self.thinking.clear();
                return shown;
            }
            // What the model says after a surprise is shown under it.
            EventKind::Model {
                content,
                calls,
                reasoning,
                ..
            } => {
                self.thinking.clear();
                return self.thoughts && !reasoning.trim().is_empty()
                    || !self.tools.is_empty() && !calls.is_empty() && !content.trim().is_empty();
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

    pub fn complete(&mut self) {
        self.live = false;
        self.thinking.clear();
        self.tools.retain(|t| {
            matches!(
                self.events[t.index].kind,
                EventKind::StepEnd { .. } | EventKind::Watch { .. }
            )
        });
    }

    pub fn set_mode(&mut self, mode: ToolView) {
        self.tools_open = mode == ToolView::Full;
        for tool in &mut self.tools {
            tool.expanded = self.tools_open;
            tool.show_all = self.tools_open;
        }
    }

    pub fn has_heading(&self, action: Action) -> bool {
        match action {
            Action::Tools => !self.tools.is_empty(),
            Action::Thoughts => {
                self.thoughts && thoughts(&self.events).next().is_some() || self.opens_from_phase()
            }
            _ => false,
        }
    }

    pub fn default_heading(&self) -> Option<Action> {
        [Action::Tools, Action::Thoughts]
            .into_iter()
            .find(|&action| self.has_heading(action))
    }

    pub fn activate(&mut self, action: Action) {
        match action {
            Action::Thoughts => self.thoughts_open = self.thoughts && !self.thoughts_open,
            Action::Tools if !self.tools.is_empty() => self.tools_open = !self.tools_open,
            Action::Output(index) if self.tools_open => {
                if let Some(tool) = self.tools.get_mut(index).filter(|t| t.expanded) {
                    tool.show_all = !tool.show_all;
                }
            }
            Action::Tool(index) if self.tools_open => {
                if let Some(tool) = self.tools.get_mut(index) {
                    tool.expanded = !tool.expanded;
                }
            }
            _ => {}
        }
    }

    /// What the folded list must not hide: checks that fail on the files as
    /// they are, and what was not allowed to run.
    fn setbacks(&self) -> [(usize, &'static str, Tone); 2] {
        let denied = self.tools.iter().filter(|t| {
            matches!(
                self.events[t.index].kind,
                EventKind::StepEnd {
                    status: StepStatus::Denied,
                    ..
                }
            )
        });
        let failed = match verdict(&self.events) {
            Some(Verdict::Failed(commands)) => commands.len(),
            _ => 0,
        };
        [
            (failed, "failed", theme::AMBER),
            (denied.count(), "denied", theme::RED),
        ]
    }

    pub fn rows(
        &self,
        columns: usize,
        paint: &Paint,
        buttons: &mut Vec<(usize, Action)>,
    ) -> Vec<String> {
        let indent = theme::indent(columns);
        let grid = theme::grid(columns);
        let mut rows = vec![];
        // Below a row, a rail in the margin ties its details to it.
        let room = grid.saturating_sub(2).max(1);
        let rail = |tone: Tone, line: &str| {
            let bar = theme::tint(paint, tone, "│");
            if line.is_empty() || grid < 4 {
                format!("{indent}{bar}")
            } else {
                format!("{indent}{bar} {line}")
            }
        };
        let heading = |open: bool, name: &str| {
            let arrow = if open { "⌄" } else { "›" };
            theme::fit(&format!("{arrow} {name}"), grid)
        };
        let thoughts: Vec<&str> = if self.thoughts {
            thoughts(&self.events).collect()
        } else {
            Vec::new()
        };
        if !thoughts.is_empty() {
            buttons.push((rows.len(), Action::Thoughts));
            let title = heading(self.thoughts_open, &thought_for(&self.events));
            let title = theme::tint(paint, theme::MUTED, &title);
            rows.push(format!("{indent}{title}"));
        }
        if self.thoughts_open {
            let now = Some(self.thinking.trim()).filter(|text| !text.is_empty());
            for (i, thought) in thoughts.into_iter().chain(now).enumerate() {
                if i > 0 {
                    rows.push(rail(theme::LINE, ""));
                }
                rows.extend(
                    markdown::literal(thought, room)
                        .iter()
                        .map(|line| rail(theme::LINE, &theme::tint(paint, theme::MUTED, line))),
                );
            }
        }
        if self.tools.is_empty() && !rows.is_empty() {
            rows.push(String::new());
        }
        if !self.tools.is_empty() {
            let title = heading(self.tools_open, &count(self.tools.len(), "tool"));
            let mut used = title.width();
            let mut title = theme::tint(paint, theme::MUTED, &title);
            for (n, what, tone) in self.setbacks() {
                let text = format!("{n} {what}");
                if n > 0 && used + 3 + text.width() <= grid {
                    used += 3 + text.width();
                    title.push_str(&theme::tint(paint, theme::DIM, " · "));
                    title.push_str(&theme::tint(paint, tone, &text));
                }
            }
            buttons.push((rows.len(), Action::Tools));
            rows.push(format!("{indent}{title}"));
            if self.tools_open {
                for (i, tool) in self.tools.iter().enumerate() {
                    buttons.push((rows.len(), Action::Tool(i)));
                    let step = describe(&self.events, tool.index);
                    rows.push(format!("{indent}{}", step.row(grid, paint)));
                    if tool.expanded {
                        let (lines, more) = details_rows(&self.events, tool, room, paint);
                        for (at, line) in lines.iter().enumerate() {
                            if more == Some(at) {
                                buttons.push((rows.len(), Action::Output(i)));
                            }
                            rows.push(rail(theme::LINE, line));
                        }
                    } else if step.loud {
                        let (lines, note) = surprise_rows(&self.events, tool.index, room, paint);
                        rows.extend(lines.iter().map(|line| rail(theme::AMBER, line)));
                        rows.extend(note.iter().map(|line| rail(theme::LINE, line)));
                    }
                }
            }
            rows.push(String::new());
        }
        if self.live {
            return rows;
        }
        // In one column with your messages.
        let width = grid.saturating_sub(2).max(1);
        let failed = matches!(end(&self.events), Some((FinishStatus::Error, ..)));
        rows.extend(
            answer(&self.events, width, paint)
                .into_iter()
                .chain(verdict_rows(&self.events, width, paint))
                .enumerate()
                .map(|(i, line)| match i {
                    0 if failed && grid > 4 => {
                        format!("{indent}{} {line}", theme::tint(paint, theme::RED, "×"))
                    }
                    _ => format!("{indent}  {line}"),
                }),
        );
        if !rows.is_empty() {
            rows.push(String::new());
        }
        rows
    }
}

/// The farthest column the notes of the tool list line up at.
const NOTE_EDGE: usize = 100;

/// What one row of the tool list says.
struct Step {
    mark: &'static str,
    tone: Tone,
    verb: String,
    target: String,
    note: String,
    note_tone: Tone,
    /// Something went otherwise than predicted: the row stands out.
    loud: bool,
}

impl Step {
    fn row(&self, grid: usize, p: &Paint) -> String {
        // The mark and the verb, each with a space after it.
        let left = 3 + self.verb.width();
        let mark = theme::tint(p, self.tone, self.mark);
        if grid <= left + 2 {
            let text = format!("{} {}", self.verb, self.target);
            return format!("{mark} {}", theme::fit(&text, grid.saturating_sub(2)));
        }
        let note_width = self.note.width();
        // On a narrow screen the target matters more than the note beside it.
        let noted = note_width > 0 && grid >= left + note_width + 10;
        let room = grid - left - if noted { note_width + 2 } else { 0 };
        let target = theme::fit(&self.target, room);
        let verb = format!("{} ", self.verb);
        let (verb, shown) = if self.loud {
            (theme::tint(p, self.tone, &verb), p.wrap("1", &target))
        } else {
            (
                theme::tint(p, theme::MUTED, &verb),
                theme::tint(p, theme::BODY, &target),
            )
        };
        let mut row = format!("{mark} {verb}{shown}");
        if noted {
            // In a wide window the note keeps near its row, unless the row is long.
            let taken = left + target.width() + note_width;
            let edge = if taken + 2 <= NOTE_EDGE {
                grid.min(NOTE_EDGE)
            } else {
                grid
            };
            row.push_str(&" ".repeat(edge - taken));
            row.push_str(&if self.loud {
                theme::strong(p, self.note_tone, &self.note)
            } else {
                theme::tint(p, self.note_tone, &self.note)
            });
        }
        row
    }
}

/// Recorded text as one printable row.
fn one_row(text: &str) -> String {
    super::listing::inline(text)
        .chars()
        .filter(|c| !c.is_control())
        .collect()
}

fn verb(tool: &str, active: bool, summary: &str) -> String {
    let (running, done) = match tool {
        "shell" => ("running", "ran"),
        "read" => ("reading", "read"),
        "edit" => ("editing", "edited"),
        "write" => ("writing", "wrote"),
        "search" if summary.starts_with("files") => ("listing", "listed"),
        "search" => ("grep", "grepped"),
        "watch" => ("watch", "watch"),
        "job" if summary.ends_with(" kill") => ("killing", "killed"),
        "job" if summary.contains(" until ") => ("waiting", "waited"),
        "job" => ("checking", "checked"),
        other => return theme::fit(&one_row(other), 7),
    };
    (if active { running } else { done }).into()
}

/// What a step that never ran would have done.
fn wish(tool: &str, summary: &str) -> String {
    match tool {
        "shell" => "run".into(),
        "read" | "edit" | "write" | "watch" => tool.into(),
        "search" if summary.starts_with("files") => "list".into(),
        "search" => "grep".into(),
        other => theme::fit(&one_row(other), 7),
    }
}

/// What the running step does, for the line that says Sage is at work.
pub(super) fn doing(events: &[Event]) -> Option<(String, String)> {
    let at = events.iter().rposition(|e| {
        matches!(
            e.kind,
            EventKind::StepStart { .. } | EventKind::StepEnd { .. }
        )
    })?;
    let EventKind::StepStart { tool, .. } = &events[at].kind else {
        return None;
    };
    if matches!(tool.as_str(), "ask" | "finish") {
        return None;
    }
    let step = describe(events, at);
    Some((step.verb, step.target))
}

/// The changed line a reader would jump to, numbered as the file is now.
fn first_changed_line(change: &FileChange) -> Option<u32> {
    change.hunks.iter().find_map(|hunk| {
        let kept = hunk.lines.iter().take_while(|l| l.starts_with(' ')).count();
        (kept < hunk.lines.len()).then(|| hunk.new_start + kept as u32)
    })
}

fn target(tool: &str, summary: &str, change: Option<&FileChange>) -> String {
    let text = one_row(summary);
    if !matches!(tool, "edit" | "write") {
        return text;
    }
    if let Some(change) = change {
        let path = one_row(&change.path);
        return match first_changed_line(change) {
            Some(line) if !change.created => format!("{path}:{line}"),
            _ => path,
        };
    }
    // No result yet: an anchor such as `@3ab` reads as its line number.
    if let Some((path, range)) = text.rsplit_once(" @") {
        let line: String = range.chars().take_while(char::is_ascii_digit).collect();
        if !line.is_empty() {
            return format!("{path}:{line}");
        }
    }
    text
}

/// The exit code a shell result reports in its first line.
fn exit_code(observation: &str) -> Option<i64> {
    let head = observation.lines().next()?;
    let at = head
        .find("got exit ")
        .map(|i| i + "got exit ".len())
        .or_else(|| head.starts_with("[ok] exit ").then_some("[ok] exit ".len()))
        .or_else(|| {
            head.starts_with("[FAILED] exit ")
                .then_some("[FAILED] exit ".len())
        })?;
    head[at..]
        .split(|c: char| !c.is_ascii_digit() && c != '-')
        .next()?
        .parse()
        .ok()
}

/// What the last check seen among these events said.
fn last_check(events: &[Event]) -> Option<WatchState> {
    events.iter().rev().find_map(|e| match e.kind {
        EventKind::Watch { state, .. } => Some(state),
        _ => None,
    })
}

fn describe_check(command: &str, state: WatchState, change: WatchChange) -> Step {
    let (mark, tone, note, note_tone) = match state {
        WatchState::Pass => ("●", theme::SAGE, "passed", theme::SAGE),
        // The first run of a check only takes its measure.
        WatchState::Fail if change == WatchChange::New => {
            ("●", theme::SAGE, "failed", theme::MUTED)
        }
        WatchState::Fail => ("◆", theme::AMBER, "failed", theme::AMBER),
        WatchState::Unknown => ("◇", theme::MUTED, "not run", theme::MUTED),
    };
    Step {
        mark,
        tone,
        verb: "ran".into(),
        target: one_row(command),
        note: note.into(),
        note_tone,
        loud: false,
    }
}

fn describe(events: &[Event], i: usize) -> Step {
    if let EventKind::Watch {
        cmd, state, change, ..
    } = &events[i].kind
    {
        return describe_check(cmd, *state, *change);
    }
    let start = step_start(events, i);
    let summary = match start.map(|s| &events[s].kind) {
        Some(EventKind::StepStart { summary, .. }) => one_row(summary),
        _ => String::new(),
    };
    let (tool, result) = match &events[i].kind {
        EventKind::StepStart { tool, .. } => (tool.as_str(), None),
        EventKind::StepEnd {
            tool,
            status,
            observation,
            explicit,
            change,
            ..
        } => (
            tool.as_str(),
            Some((*status, observation.as_str(), *explicit, change.as_ref())),
        ),
        _ => unreachable!("a row is a step or a check"),
    };
    let mut step = Step {
        mark: "●",
        tone: theme::SAGE,
        verb: verb(tool, result.is_none(), &summary),
        target: target(tool, &summary, result.and_then(|r| r.3)),
        note: String::new(),
        note_tone: theme::MUTED,
        loud: false,
    };
    let mut set = |mark, tone, note: &str, note_tone| {
        step.mark = mark;
        step.tone = tone;
        step.note = note.into();
        step.note_tone = note_tone;
    };
    match result {
        None if waiting(events, i) => set("?", theme::AMBER, "needs approval", theme::AMBER),
        None => set("◇", theme::MUTED, "", theme::MUTED),
        Some((StepStatus::Error, ..)) => set("×", theme::RED, "error", theme::RED),
        Some((StepStatus::Denied, ..)) => {
            set("×", theme::RED, "denied", theme::RED);
            step.verb = wish(tool, &summary);
        }
        Some((StepStatus::Running, ..)) => set("◇", theme::MUTED, "running", theme::MUTED),
        Some((StepStatus::Skipped, ..)) => set("◇", theme::MUTED, "skipped", theme::MUTED),
        Some((StepStatus::Surprise, observation, explicit, _)) => {
            // A command can end well and still not do what was predicted.
            let failed = exit_code(observation).is_some_and(|code| code != 0);
            let note = if tool == "shell" && explicit && !failed {
                "unexpected"
            } else {
                "failed"
            };
            set("◆", theme::AMBER, note, theme::AMBER);
            step.loud = true;
        }
        Some((StepStatus::Ok, observation, explicit, change)) => {
            let check = start.and_then(|s| last_check(&events[s..i]));
            let code = exit_code(observation).filter(|&code| tool == "shell" && code != 0);
            if let Some(change) = change {
                step.note = if change.created {
                    format!("+{}", change.added)
                } else {
                    format!("+{} −{}", change.added, change.removed)
                };
            } else if explicit && (code.is_some() || check == Some(WatchState::Fail)) {
                step.note = "failed, as expected".into();
            } else if check == Some(WatchState::Fail) {
                set("◆", theme::AMBER, "failed", theme::AMBER);
            } else if let Some(code) = code {
                step.note = format!("exit {code}");
            } else if check == Some(WatchState::Pass) {
                set("●", theme::SAGE, "passed", theme::SAGE);
            }
        }
    }
    step
}

/// `exit 0 · has "PASS"`, as the record has it, read as `exit 0, PASS`.
fn expected_text(expect: &str) -> String {
    let needle = |text: &str| text.replace("\\\"", "\"").replace("\\\\", "\\");
    expect
        .split(" · ")
        .filter_map(|part| {
            let quoted = |head: &str| {
                part.strip_prefix(head)
                    .and_then(|t| t.strip_suffix('"'))
                    .map(needle)
            };
            if part == "any exit" {
                None
            } else if part == "exit ≠ 0" {
                Some("a nonzero exit".into())
            } else if let Some(text) = quoted("has \"") {
                Some(text)
            } else if let Some(text) = quoted("lacks \"") {
                Some(format!("no {text}"))
            } else {
                Some(part.to_owned())
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// The exit code and the line of output that says what went wrong.
fn got_text(tool: &str, observation: &str, violations: &[String]) -> String {
    let output = observation
        .split("\n--- where (")
        .next()
        .unwrap_or_default()
        .lines()
        .skip(1)
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('…') && *l != "(no output)")
        .collect::<Vec<_>>();
    if tool != "shell" {
        // The first line of an edit or a write names what is wrong with it.
        let head = observation.lines().next().unwrap_or_default();
        return one_row(head.strip_prefix("[SURPRISE] ").unwrap_or(head));
    }
    // A traceback ends with its error; everything else tends to lead with it.
    let line = if output.iter().any(|l| l.starts_with("Traceback ")) {
        output.last()
    } else {
        output
            .iter()
            .find(|l| {
                ["FAIL", "fail", "Error", "error", "panicked", "assert"]
                    .iter()
                    .any(|word| l.contains(word))
            })
            .or(output.first())
    };
    match (exit_code(observation), line) {
        (Some(code), Some(line)) => format!("exit {code}, {}", one_row(line)),
        (Some(code), None) => format!("exit {code}"),
        (None, Some(line)) => one_row(line),
        (None, None) if violations.is_empty() => {
            let head = observation.lines().next().unwrap_or_default();
            one_row(head.strip_prefix("[SURPRISE] ").unwrap_or(head))
        }
        (None, None) => one_row(&violations.join("; ")),
    }
}

/// Make the value after the last "got" stand out, as test failures word it.
fn mark_got(line: &str, p: &Paint) -> String {
    let Some(at) = line.rfind("got ").map(|at| at + "got ".len()) else {
        return line.to_owned();
    };
    let len = line[at..]
        .find(|c: char| c.is_whitespace() || c == ',' || c == ';')
        .unwrap_or(line.len() - at);
    if len == 0 {
        return line.to_owned();
    }
    format!(
        "{}{}{}",
        &line[..at],
        theme::strong(p, theme::AMBER, &line[at..at + len]),
        &line[at + len..]
    )
}

/// The lines of the file as a change left them, by number, each with the line it
/// replaced, if it replaced one.
fn after_lines(change: &FileChange) -> BTreeMap<u32, (String, Option<String>)> {
    let mut lines = BTreeMap::new();
    for hunk in &change.hunks {
        let mut number = hunk.new_start;
        let mut removed = std::collections::VecDeque::new();
        for line in &hunk.lines {
            let mut chars = line.chars();
            let kind = chars.next();
            let text = markdown::clean(chars.as_str());
            match kind {
                Some('-') => removed.push_back(text),
                Some('+') => {
                    lines.insert(number, (text, removed.pop_front()));
                    number += 1;
                }
                _ => {
                    removed.clear();
                    lines.insert(number, (text, None));
                    number += 1;
                }
            }
        }
    }
    lines
}

/// Where `new` differs from `old`. Something only added takes the word before
/// it along, so that `$2` turned into `$2 + $3` is marked whole.
fn changed_span(old: &str, new: &str) -> Option<Range<usize>> {
    let prefix: usize = old
        .chars()
        .zip(new.chars())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len_utf8())
        .sum();
    let limit = (old.len() - prefix).min(new.len() - prefix);
    let mut suffix = 0;
    for (a, b) in old[prefix..].chars().rev().zip(new[prefix..].chars().rev()) {
        if a != b || suffix + a.len_utf8() > limit {
            break;
        }
        suffix += a.len_utf8();
    }
    let end = new.len() - suffix;
    if end <= prefix {
        return None;
    }
    let mut start = prefix;
    if old[prefix..old.len() - suffix].trim().is_empty() {
        start = new[..prefix]
            .trim_end()
            .char_indices()
            .rev()
            .find(|(_, c)| c.is_whitespace())
            .map_or(0, |(i, c)| i + c.len_utf8());
    }
    let span = &new[start..end];
    let first = start + span.len() - span.trim_start().len();
    let last = end - (span.len() - span.trim_end().len());
    (first < last).then_some(first..last)
}

struct SourceLine {
    number: u32,
    text: String,
    target: bool,
    mark: Option<Range<usize>>,
}

/// The line at fault and the one before it, out of the file as a change left it.
fn from_change(change: &FileChange, number: u32) -> Option<Vec<SourceLine>> {
    let after = after_lines(change);
    let (text, old) = after.get(&number)?;
    let mut lines = Vec::new();
    if let Some((before, _)) = number.checked_sub(1).and_then(|n| after.get(&n)) {
        lines.push(SourceLine {
            number: number - 1,
            text: before.clone(),
            target: false,
            mark: None,
        });
    }
    lines.push(SourceLine {
        number,
        text: text.clone(),
        target: true,
        mark: old.as_deref().and_then(|old| changed_span(old, text)),
    });
    Some(lines)
}

/// The same, out of the source Sage appended to a failed command for the model.
fn from_where_block(observation: &str) -> Option<(String, Vec<SourceLine>)> {
    let (_, block) =
        observation.split_once("\n--- where (current file content; anchors work in edit) ---\n")?;
    let mut path = "";
    let mut before: Option<(u32, &str)> = None;
    for line in block.lines() {
        let target = line.starts_with("> ");
        let anchored = line
            .strip_prefix("> ")
            .or_else(|| line.strip_prefix("  "))
            .and_then(|rest| rest.split_once('|'))
            .and_then(|(anchor, text)| {
                let number = anchor.trim_end_matches(|c: char| c.is_ascii_alphabetic());
                Some((number.parse::<u32>().ok()?, text))
            });
        let Some((number, text)) = anchored else {
            path = line;
            before = None;
            continue;
        };
        if !target {
            before = Some((number, text));
            continue;
        }
        let mut lines = Vec::new();
        if let Some((n, text)) = before.filter(|(n, _)| n + 1 == number) {
            lines.push(SourceLine {
                number: n,
                text: markdown::clean(text),
                target: false,
                mark: None,
            });
        }
        lines.push(SourceLine {
            number,
            text: markdown::clean(text),
            target: true,
            mark: None,
        });
        return Some((one_row(path), lines));
    }
    None
}

/// The line number that the output gives for this file, as in `calc.py:12`.
fn named_line(output: &str, path: &str) -> Option<u32> {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let needle = format!("{name}:");
    output.match_indices(&needle).find_map(|(at, _)| {
        output[at + needle.len()..]
            .split(|c: char| !c.is_ascii_digit())
            .next()?
            .parse()
            .ok()
    })
}

/// The source behind a surprise: what the output points at, or else what the
/// same script had just edited.
fn excerpt(events: &[Event], at: usize) -> Option<(String, Vec<SourceLine>)> {
    let EventKind::StepEnd {
        turn, observation, ..
    } = &events[at].kind
    else {
        return None;
    };
    let edits = events[..=at]
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::StepEnd {
                turn,
                change: Some(change),
                ..
            } => Some((*turn, change)),
            _ => None,
        })
        .collect::<Vec<_>>();
    if let Some((path, mut lines)) = from_where_block(observation) {
        // Mark what an edit of this reply had changed in the line at fault.
        if let Some(line) = lines.iter_mut().find(|l| l.target) {
            line.mark = edits.iter().rev().find_map(|(_, change)| {
                if !path.ends_with(change.path.as_str()) && !change.path.ends_with(&path) {
                    return None;
                }
                let after = after_lines(change);
                let (text, old) = after.get(&line.number)?;
                (*text == line.text)
                    .then(|| changed_span(old.as_deref()?, text))
                    .flatten()
            });
        }
        return Some((path, lines));
    }
    for (_, change) in edits.iter().rev() {
        if let Some(number) = named_line(observation, &change.path)
            && let Some(lines) = from_change(change, number)
        {
            return Some((one_row(&change.path), lines));
        }
    }
    let (_, change) = edits.iter().rev().find(|(t, _)| t == turn)?;
    let lines = from_change(change, first_changed_line(change)?)?;
    Some((one_row(&change.path), lines))
}

/// One line of source, cut to fit, with its changed part marked and kept in view.
fn source_text(line: &SourceLine, room: usize, p: &Paint) -> String {
    let tone = if line.target { theme::BODY } else { theme::DIM };
    let mut text = line.text.clone();
    let mut mark = line.mark.clone();
    if let Some(span) = mark.clone()
        && text[..span.end].width() > room
    {
        let mut from = 0;
        for (i, c) in text[..span.start].char_indices() {
            if text[from..span.end].width() < room {
                break;
            }
            from = i + c.len_utf8();
        }
        let ellipsis = "…".len();
        mark = Some(span.start - from + ellipsis..span.end - from + ellipsis);
        text = format!("…{}", &text[from..]);
    }
    let shown = theme::fit(&text, room);
    let kept = if shown == text {
        shown.len()
    } else {
        shown.len().saturating_sub("…".len())
    };
    match mark {
        Some(span) if span.start < kept => {
            let end = span.end.min(kept);
            format!(
                "{}{}{}",
                theme::tint(p, tone, &shown[..span.start]),
                p.wrap(
                    &format!("1;{};{}", theme::MARK.fg(), theme::MARK_BACK.bg()),
                    &shown[span.start..end]
                ),
                theme::tint(p, tone, &shown[end..])
            )
        }
        _ => theme::tint(p, tone, &shown),
    }
}

/// What the model said after a surprise, before anything else surprised it.
fn note_after(events: &[Event], at: usize) -> Option<String> {
    for event in &events[at + 1..] {
        match &event.kind {
            EventKind::StepEnd {
                status: StepStatus::Surprise,
                ..
            } => return None,
            EventKind::Model { content, calls, .. } if !calls.is_empty() => {
                if content.contains("<tool_call>")
                    || calls.iter().any(|call| call.id.starts_with("text_"))
                {
                    return None;
                }
                return markdown::clean(content)
                    .lines()
                    .map(str::trim)
                    .find(|line| !line.is_empty())
                    .map(str::to_owned);
            }
            _ => {}
        }
    }
    None
}

/// At most two rows of `text`, saying so where more was cut.
fn two_rows(text: &str, width: usize) -> Vec<String> {
    let mut rows = markdown::literal(text, width);
    if rows.len() > 2 {
        rows.truncate(2);
        let last = format!("{} …", rows[1]);
        rows[1] = theme::fit(&last, width);
    }
    rows
}

/// What shows under a surprise without opening anything: the prediction, the
/// result, the source behind it and, below, what the model made of it.
fn surprise_rows(
    events: &[Event],
    at: usize,
    width: usize,
    p: &Paint,
) -> (Vec<String>, Vec<String>) {
    let EventKind::StepEnd {
        tool,
        observation,
        violations,
        explicit,
        ..
    } = &events[at].kind
    else {
        return Default::default();
    };
    let expect = step_start(events, at).and_then(|s| match &events[s].kind {
        EventKind::StepStart {
            expect: Some(expect),
            ..
        } if *explicit => Some(expected_text(expect)),
        _ => None,
    });
    let mut rows = Vec::new();
    let labels = 11.min(width / 2);
    let room = width.saturating_sub(labels).max(1);
    let mut field = |name: &str, value: &str, got: bool| {
        for (i, line) in two_rows(value, room).iter().enumerate() {
            let name = if i == 0 {
                markdown::clip(name, labels.saturating_sub(1))
            } else {
                ""
            };
            let value = if got {
                mark_got(line, p)
            } else {
                theme::tint(p, theme::BODY, line)
            };
            rows.push(format!(
                "{}{value}",
                theme::tint(p, theme::MUTED, &format!("{name:<labels$}"))
            ));
        }
    };
    if let Some(expect) = expect.filter(|e| !e.is_empty()) {
        field("expected", &expect, false);
    }
    field("got", &got_text(tool, observation, violations), true);
    if let Some((path, lines)) = excerpt(events, at) {
        rows.push(String::new());
        rows.push(theme::tint(p, theme::MUTED, &theme::fit(&path, width)));
        let digits = lines.iter().map(|l| l.number.to_string().len()).max();
        let digits = digits.unwrap_or(1);
        for line in &lines {
            let tone = if line.target {
                theme::AMBER
            } else {
                theme::DIM
            };
            let number = format!("{:>digits$}  ", line.number);
            let room = width.saturating_sub(number.len()).max(1);
            rows.push(format!(
                "{}{}",
                theme::tint(p, tone, markdown::clip(&number, width)),
                source_text(line, room, p)
            ));
        }
    }
    let mut note = Vec::new();
    if let Some(said) = note_after(events, at) {
        rows.push(String::new());
        note = two_rows(&said, width)
            .iter()
            .map(|line| p.wrap(&format!("3;{}", theme::BODY.fg()), line))
            .collect();
    }
    (rows, note)
}

/// Lines of a long output in view before all of it is asked for.
const PREVIEW: usize = 5;

/// The first line of a shell result is written for the model. Of it, only what
/// the rows around the output do not say is kept.
fn shell_output(observation: &str) -> (Vec<String>, &str) {
    let (head, rest) = observation.split_once('\n').unwrap_or((observation, ""));
    if !["[ok] ", "[FAILED] ", "[SURPRISE] "]
        .iter()
        .any(|mark| head.starts_with(mark))
    {
        return (Vec::new(), observation);
    }
    let mut kept = Vec::new();
    if let Some(at) = head.find(" lines not shown") {
        let count = head[..at].rsplit(' ').next().unwrap_or_default();
        kept.push(format!("{count} lines not shown"));
    } else if rest.trim().is_empty() || rest.trim() == "(no output)" {
        return (vec!["No output".into()], "");
    }
    (kept, rest)
}

/// The line that says what went wrong: the error a traceback ends with, or else
/// the first line that speaks of one.
fn key_line(output: &[String]) -> Option<usize> {
    let lines: Vec<String> = output.iter().map(|line| markdown::clean(line)).collect();
    let end = lines
        .iter()
        .position(|line| line.starts_with("--- where ("))
        .unwrap_or(lines.len());
    let names_error = |line: &String| {
        let word = line.split([':', ' ']).next().unwrap_or_default();
        word.len() > 5 && (word.ends_with("Error") || word.ends_with("Exception"))
    };
    lines[..end].iter().rposition(names_error).or_else(|| {
        lines[..end].iter().position(|line| {
            ["error", "Error", "FAIL", "panicked", "assert"]
                .iter()
                .any(|word| line.contains(word))
        })
    })
}

/// Everything recorded about one step, opened by a click on its row. Also
/// returns which of the lines shows and hides the rest of a long output.
fn details_rows(
    events: &[Event],
    entry: &Tool,
    width: usize,
    p: &Paint,
) -> (Vec<String>, Option<usize>) {
    let mut rows = Vec::new();
    let push = |rows: &mut Vec<String>, text: &str, tone: Tone| {
        rows.extend(
            markdown::literal(text, width)
                .iter()
                .map(|line| theme::tint(p, tone, line)),
        );
    };
    // Output keeps its indentation. A rule of dashes is cut, not wrapped.
    let verbatim = |text: &str, tone: Tone| -> Vec<String> {
        let text = markdown::clean(text).replace('\r', "");
        text.trim_end_matches('\n')
            .split('\n')
            .flat_map(|line| {
                let rule = line.len() >= 3
                    && line.chars().next().is_some_and(|first| {
                        matches!(first, '-' | '=' | '─' | '━' | '═')
                            && line.trim_end().chars().all(|c| c == first)
                    });
                if rule {
                    vec![markdown::clip(line.trim_end(), width).to_owned()]
                } else {
                    fixed_rows(line, width)
                }
            })
            .map(|line| theme::tint(p, tone, &line))
            .collect()
    };
    let i = entry.index;
    let mut output = Vec::new();
    let mut footer = None;
    // The last line of the output that a preview shows, where that is not
    // simply the fifth: the one that says what went wrong.
    let mut preview_end = None;
    let mut warnings = Vec::new();
    match &events[i].kind {
        EventKind::Watch { cmd, detail, .. } => {
            push(&mut rows, &format!("$ {cmd}"), theme::BODY);
            output = verbatim(detail, theme::MUTED);
        }
        EventKind::StepStart { turn, tool, .. } | EventKind::StepEnd { turn, tool, .. } => {
            let running = matches!(events[i].kind, EventKind::StepStart { .. });
            let mut explained = false;
            if let Some(start) = step_start(events, i)
                && let EventKind::StepStart {
                    summary, expect, ..
                } = &events[start].kind
                && (tool == "shell" || running)
            {
                let command = operation(&events[..=start], *turn, tool, summary);
                let command = command
                    .split('\n')
                    .filter(|line| !line.starts_with("expect: "))
                    .collect::<Vec<_>>()
                    .join("\n");
                let command = match command.strip_prefix("cmd: ") {
                    Some(command) => format!("$ {command}"),
                    None => command,
                };
                // The row above says it already where it had room for all of it.
                if running || command.contains('\n') || command.width() + 32 > width {
                    push(&mut rows, &command, theme::BODY);
                    rows.push(String::new());
                }
                let mut field = |name: &str, value: &str| {
                    const LABEL: usize = 10;
                    let room = width.saturating_sub(LABEL).max(1);
                    for (n, line) in markdown::literal(value, room).iter().enumerate() {
                        let name = if n == 0 { name } else { "" };
                        let name = markdown::clip(name, width.saturating_sub(1).min(LABEL));
                        rows.push(theme::fit_painted(
                            &format!(
                                "{}{}",
                                theme::tint(p, theme::MUTED, &format!("{name:<LABEL$}")),
                                theme::tint(p, theme::BODY, line)
                            ),
                            width,
                        ));
                    }
                };
                if let Some(expect) = expect {
                    let expect = expected_text(expect);
                    if !expect.is_empty() {
                        field("expected", &expect);
                    }
                    if let EventKind::StepEnd {
                        status: StepStatus::Surprise,
                        observation,
                        violations,
                        ms,
                        ..
                    } = &events[i].kind
                    {
                        let got = match exit_code(observation) {
                            Some(code) => format!("exit {code}"),
                            None => one_row(&violations.join("; ")),
                        };
                        field("got", &format!("{got} after {}", fmt_duration(*ms)));
                        explained = true;
                    }
                }
            }
            if let EventKind::StepEnd {
                status,
                observation,
                violations,
                ms,
                hidden_bytes,
                change,
                ..
            } = &events[i].kind
            {
                output = match change {
                    Some(change) if *status == StepStatus::Ok => change
                        .hunks
                        .iter()
                        .flat_map(|hunk| &hunk.lines)
                        .flat_map(|line| {
                            let tone = match line.chars().next() {
                                Some('-') => theme::RED,
                                Some('+') => theme::SAGE,
                                _ => theme::DIM,
                            };
                            verbatim(line, tone)
                        })
                        .collect(),
                    _ if observation.trim().is_empty() => {
                        vec![theme::tint(p, theme::MUTED, "No output")]
                    }
                    _ if tool == "shell" => {
                        // How it ended is said around the output, in words for people.
                        let (head, rest) = shell_output(observation);
                        head.iter()
                            .map(|line| theme::tint(p, theme::DIM, &theme::fit(line, width)))
                            .chain(if rest.trim().is_empty() {
                                Vec::new()
                            } else {
                                verbatim(rest, theme::MUTED)
                            })
                            .collect()
                    }
                    _ => verbatim(observation, theme::MUTED),
                };
                if matches!(status, StepStatus::Surprise | StepStatus::Error) {
                    preview_end = key_line(&output);
                    if let Some(at) = preview_end {
                        output[at] = theme::tint(p, theme::BODY, &markdown::clean(&output[at]));
                    }
                }
                if *hidden_bytes > 0 {
                    warnings.push((
                        format!("{hidden_bytes} bytes omitted from the recorded result"),
                        theme::DIM,
                    ));
                }
                if !explained {
                    warnings.extend(violations.iter().map(|v| (v.clone(), theme::AMBER)));
                    footer = Some(format!("{} · {}", fmt_duration(*ms), word(*status)));
                }
            } else {
                footer = Some(if waiting(events, i) {
                    "waiting for approval".into()
                } else {
                    "running".into()
                });
            }
        }
        _ => {}
    }
    let mut more = None;
    if !output.is_empty() {
        if rows.last().is_some_and(|row| !row.is_empty()) {
            rows.push(String::new());
        }
        let hidden = output.len().saturating_sub(PREVIEW);
        if hidden > 0 && !entry.show_all {
            let end = preview_end.map_or(PREVIEW, |at| (at + 1).max(PREVIEW));
            output.truncate(end);
            output.drain(..end - PREVIEW);
        }
        rows.extend(output);
        if hidden > 0 {
            more = Some(rows.len());
            let name = if entry.show_all {
                "show less".into()
            } else {
                format!(
                    "show {hidden} more {}",
                    if hidden == 1 { "line" } else { "lines" }
                )
            };
            push_one(&mut rows, &name, theme::SAGE, width, p);
        }
    }
    for (warning, tone) in warnings {
        push(&mut rows, &warning, tone);
    }
    if let Some(footer) = footer {
        push(&mut rows, &footer, theme::DIM);
    }
    (rows, more)
}

/// A control is always a single row, so that its click target is that row.
fn push_one(rows: &mut Vec<String>, text: &str, tone: Tone, width: usize, p: &Paint) {
    rows.push(theme::tint(p, tone, &theme::fit(text, width)));
}

fn word(status: StepStatus) -> &'static str {
    match status {
        StepStatus::Ok => "ok",
        StepStatus::Surprise => "failed",
        StepStatus::Error => "error",
        StepStatus::Running => "running",
        StepStatus::Denied => "denied",
        StepStatus::Skipped => "skipped",
    }
}

/// What the model thought before each of its answers, where it says so.
fn thoughts(events: &[Event]) -> impl Iterator<Item = &str> {
    events.iter().filter_map(|e| match &e.kind {
        EventKind::Model { reasoning, .. } => {
            Some(reasoning.trim()).filter(|text| !text.is_empty())
        }
        _ => None,
    })
}

/// How long all of a reply's thoughts took. Older sessions have no time for them.
fn thought_for(events: &[Event]) -> String {
    let ms: u64 = events
        .iter()
        .map(|e| match &e.kind {
            EventKind::Model { thought_ms, .. } => *thought_ms,
            _ => 0,
        })
        .sum();
    match (ms + 500) / 1000 {
        _ if ms == 0 => "Thought".into(),
        0 | 1 => "Thought for 1 second".into(),
        seconds @ 2..60 => format!("Thought for {seconds} seconds"),
        _ => format!("Thought for {}", fmt_duration(ms)),
    }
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
    use sage_core::diff::Hunk;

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

    fn finish(status: FinishStatus, verified: bool, evidence: &str) -> Event {
        Event {
            seq: 2,
            ts: 2,
            kind: EventKind::Finish {
                status,
                summary: "done".into(),
                verified,
                evidence: evidence.into(),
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
                "provider returned HTTP 400 (request rejected): This 3K Muse window is full (3,084 prompt tokens, including Sage instructions and tools). Start a new chat, shorten your message, or reopen the shortcut with a larger window.",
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
            let tone = if status == FinishStatus::Error {
                theme::RED
            } else {
                theme::AMBER
            };
            assert_eq!(answer(&events, 80, &p), [theme::tint(&p, tone, expected)]);
            assert!(
                markdown::clean(&inline_block(&events, 1, 1, 80, &p, false))
                    .contains("verified by `a different command`")
            );
        }
    }

    #[test]
    fn a_provider_error_says_what_happened_and_what_to_do() {
        let p = Paint { on: false };
        let text = |message: &str| {
            let failed = Event {
                seq: 2,
                ts: 2,
                kind: EventKind::Finish {
                    status: FinishStatus::Error,
                    summary: message.into(),
                    verified: false,
                    evidence: String::new(),
                },
            };
            let rows = Reply::new(vec![failed], ToolView::Compact).rows(100, &p, &mut vec![]);
            rows.join("\n")
        };
        for (message, parts) in [
            (
                "provider returned HTTP 405: no details from http://x.test/v1",
                [
                    "   × This address does not take chat requests (HTTP 405)",
                    "     The address is http://x.test/v1. It gave no details.",
                    "/connect <url> <model>",
                ],
            ),
            (
                "provider returned HTTP 401: Incorrect API key provided.",
                [
                    "did not accept the API key (HTTP 401)",
                    "Incorrect API key provided.",
                    "/connect <provider> stores a new key",
                ],
            ),
            (
                "provider returned HTTP 301: http://x.test/v1 has moved to https://x.test/v1",
                [
                    "address has moved (HTTP 301)",
                    "moved to https://x.test/v1",
                    "/connect <url> <model>",
                ],
            ),
            (
                "network error: error sending request for url (http://127.0.0.1:9/v1/chat/completions)",
                [
                    "× Sage cannot reach 127.0.0.1:9",
                    "Check that you are online",
                    "Then send your",
                ],
            ),
        ] {
            let shown = text(message);
            for part in parts {
                assert!(shown.contains(part), "{part:?} is missing from\n{shown}");
            }
        }
        // What has no better words keeps its own.
        assert!(
            text("provider returned HTTP 418: teapot")
                .contains("× Stopped due to an error: provider returned HTTP 418: teapot")
        );
        assert_eq!(
            retry_reason(
                "network error: error sending request for url (http://a.test:1/v1/chat/completions)"
            ),
            "cannot reach a.test:1"
        );
        assert_eq!(
            retry_reason("provider returned HTTP 503: busy"),
            "this model is busy"
        );
        // One for each kind of failure, and none of them speaks of the user.
        for (error, what) in [
            (
                "429 (model busy): Provider returned error",
                "This model is busy (HTTP 429)",
            ),
            (
                "529 (model busy): Overloaded",
                "This model is busy (HTTP 529)",
            ),
            ("429 (rate limit): slow", "Rate limit reached (HTTP 429)"),
            ("429 (daily limit): x", "Daily limit reached (HTTP 429)"),
            (
                "402 (no credit): x",
                "No credit left with this provider (HTTP 402)",
            ),
            (
                "403 (spending limit): x",
                "Spending limit reached (HTTP 403)",
            ),
            (
                "403 (no access): x",
                "This API key has no access to the model (HTTP 403)",
            ),
            (
                "404 (model not available): x",
                "This model is not available (HTTP 404)",
            ),
            (
                "504 (timeout): x",
                "The provider took too long to answer (HTTP 504)",
            ),
            (
                "500 (server error): x",
                "The provider has a server problem (HTTP 500)",
            ),
            (
                "400 (request rejected): x",
                "The provider rejected the request (HTTP 400)",
            ),
        ] {
            let shown = text(&format!("provider returned HTTP {error}"));
            assert!(shown.contains(&format!("× {what}\n")), "{what}:\n{shown}");
            assert!(shown.contains("with /"), "{shown}");
        }
        let busy = "provider returned HTTP 429 (model busy): a/b:free is rate-limited upstream";
        let shown = text(busy);
        assert!(shown.contains("/model openrouter/free"), "{shown}");
        assert!(!shown.contains("upstream"), "{shown}");
    }

    #[test]
    fn a_failing_check_is_named_and_shows_on_the_folded_list() {
        let mut events = story();
        // The story up to the failed check, then the end.
        events.truncate(5);
        events.push(finish(
            FinishStatus::Done,
            false,
            "watch tests has no passing result for the current files",
        ));
        let p = Paint { on: false };
        let mut reply = Reply::new(events, ToolView::Compact);
        let text = reply.rows(88, &p, &mut vec![]).join("\n");
        assert!(text.contains("› 2 tools · 1 failed"), "{text}");
        assert!(text.contains("! check failed: sh check.sh"), "{text}");
        assert!(
            !text.contains("not checked") && !text.contains("watch"),
            "{text}"
        );
        reply.activate(Action::Tools);
        reply.activate(Action::Tool(1));
        let text = reply.rows(88, &p, &mut vec![]).join("\n");
        for part in [
            "│ expected  exit 0, PASS",
            "│ got       exit 1 after 0.1s",
            "│ FAIL: expected 60, got 29",
        ] {
            assert!(text.contains(part), "{part:?} is missing from\n{text}");
        }
        assert!(
            !text.contains("SURPRISE") && !text.contains("$ sh"),
            "{text}"
        );
    }

    #[test]
    fn a_preview_ends_on_the_line_that_says_what_went_wrong() {
        let trace = "[SURPRISE] expected exit 0, got exit 1 · 0.1s\n=====\nFAIL: test_discount\n-----\nTraceback (most recent call last):\n  File \"t.py\", line 14, in test\n    self.assertEqual(a, 180)\nAssertionError: -1800 != 180\n\nRan 3 tests\n\nFAILED (failures=1)";
        let events = vec![
            step_start_event(0, "shell", "python3 -m unittest", Some("exit 0")),
            step_end(0, "shell", StepStatus::Surprise, trace, None),
        ];
        let p = Paint { on: false };
        let mut reply = Reply::new(events, ToolView::Compact);
        reply.activate(Action::Tools);
        reply.activate(Action::Tool(0));
        let text = reply.rows(88, &p, &mut vec![]).join("\n");
        assert!(
            text.contains("AssertionError: -1800 != 180\n   │ show 6 more lines"),
            "{text}"
        );
        assert!(!text.contains("====="), "{text}");
        reply.activate(Action::Output(0));
        let text = reply.rows(88, &p, &mut vec![]).join("\n");
        assert!(
            text.contains("=====") && text.contains("FAILED (failures=1)"),
            "{text}"
        );
    }

    #[test]
    fn only_what_was_established_is_called_checked() {
        use FinishStatus::{Done, Stopped, Yielded};
        let of = |status, verified, evidence| verdict(&[finish(status, verified, evidence)]);
        let checked = |partial| Some(Verdict::Checked { partial });
        let not = |why: &str| Some(Verdict::NotChecked(why.into()));
        assert_eq!(of(Done, true, "verified by `cargo test`"), checked(false));
        let partial = "verified by watch tests (the workspace is too large to see every change a command makes)";
        assert_eq!(of(Yielded, true, partial), checked(true));
        assert_eq!(of(Done, true, "no changes were made"), None);
        assert_eq!(of(Yielded, false, "no changes were made"), None);
        assert_eq!(of(Yielded, false, ""), None);
        assert_eq!(
            of(Done, false, "not checked since `a very long command`"),
            not("nothing was checked after the last command")
        );
        assert_eq!(
            of(Done, false, "unverified: docs only, nothing to run"),
            not("docs only, nothing to run")
        );
        assert_eq!(of(Done, false, ""), not(""));
        assert_eq!(
            of(Stopped, false, "not checked since the edit of a.py"),
            None
        );
        let edited = [
            step_end(
                0,
                "edit",
                StepStatus::Ok,
                "",
                Some(change("a.py", "x", "y")),
            ),
            finish(Stopped, false, "not checked since the edit of a.py"),
        ];
        assert_eq!(
            verdict(&edited),
            not("nothing was checked after the edit of a.py")
        );
    }

    #[test]
    fn a_marked_change_is_the_part_that_differs() {
        fn part<'a>(old: &str, new: &'a str) -> Option<&'a str> {
            changed_span(old, new).map(|span| &new[span])
        }
        assert_eq!(
            part("{ total += $2 } END", "{ total += $2 + $3 } END"),
            Some("$2 + $3")
        );
        assert_eq!(part("a + b", "a * b"), Some("*"));
        assert_eq!(part("é x", "é y"), Some("y"));
        assert_eq!(part("same", "same"), None);
        assert_eq!(part("abc", "ab"), None);
    }

    fn change(path: &str, old: &str, new: &str) -> FileChange {
        FileChange {
            path: path.into(),
            created: false,
            added: 1,
            removed: 1,
            hunks: vec![Hunk {
                old_start: 2,
                new_start: 2,
                lines: vec![
                    " # Prints the total.".into(),
                    format!("-{old}"),
                    format!("+{new}"),
                ],
            }],
            truncated: false,
        }
    }

    fn step_start_event(idx: u32, tool: &str, summary: &str, expect: Option<&str>) -> Event {
        Event {
            seq: u64::from(idx) * 2 + 2,
            ts: 100,
            kind: EventKind::StepStart {
                turn: 1,
                idx,
                call_id: idx.to_string(),
                tool: tool.into(),
                summary: summary.into(),
                expect: expect.map(str::to_owned),
            },
        }
    }

    fn step_end(
        idx: u32,
        tool: &str,
        status: StepStatus,
        observation: &str,
        change: Option<FileChange>,
    ) -> Event {
        Event {
            seq: u64::from(idx) * 2 + 3,
            ts: 200,
            kind: EventKind::StepEnd {
                turn: 1,
                idx,
                call_id: idx.to_string(),
                tool: tool.into(),
                status,
                observation: observation.into(),
                ms: 100,
                hidden_bytes: 0,
                violations: vec![],
                explicit: tool == "shell",
                change,
            },
        }
    }

    fn checked_by(state: WatchState, change: WatchChange) -> Event {
        Event {
            seq: 40,
            ts: 300,
            kind: EventKind::Watch {
                turn: 1,
                name: "tests".into(),
                cmd: "sh check.sh".into(),
                state,
                change,
                detail: String::new(),
            },
        }
    }

    /// An edit that goes wrong, is noticed, and is put right.
    fn story() -> Vec<Event> {
        let old = "awk '{ total += $2 } END { print total }' prices.csv";
        let wrong = "awk '{ total += $2 + $3 } END { print total }' prices.csv";
        let right = "awk '{ total += $2 * $3 } END { print total }' prices.csv";
        let output = "[SURPRISE] expected exit 0, got exit 1; expected output to contain \"PASS\", it does not · 0.1s\nFAIL: expected 60, got 29\n  computed at report.sh:3";
        let said = Event {
            seq: 20,
            ts: 250,
            kind: EventKind::Model {
                turn: 2,
                content: "I added the quantity where I should have multiplied by it.".into(),
                reasoning: String::new(),
                calls: vec![sage_core::events::CallInfo {
                    id: "next".into(),
                    name: "edit".into(),
                    arguments: "{}".into(),
                }],
                usage: Default::default(),
                cost: Some(0.001),
                finish: String::new(),
                ms: 900,
                repairs: 0,
                thought_ms: 0,
            },
        };
        vec![
            step_start_event(0, "edit", "report.sh @3ab", None),
            step_end(
                0,
                "edit",
                StepStatus::Ok,
                "report.sh: 1 replacement",
                Some(change("report.sh", old, wrong)),
            ),
            step_start_event(1, "shell", "sh check.sh", Some("exit 0 · has \"PASS\"")),
            checked_by(WatchState::Fail, WatchChange::Changed),
            step_end(1, "shell", StepStatus::Surprise, output, None),
            said,
            step_start_event(2, "edit", "report.sh @3cd", None),
            step_end(
                2,
                "edit",
                StepStatus::Ok,
                "report.sh: 1 replacement",
                Some(change("report.sh", wrong, right)),
            ),
            checked_by(WatchState::Pass, WatchChange::Flip),
            finish(FinishStatus::Done, true, "verified by watch tests"),
        ]
    }

    #[test]
    fn a_surprise_explains_itself_without_being_opened() {
        let p = Paint { on: true };
        let mut reply = Reply::new(story(), ToolView::Compact);
        let closed = markdown::clean(&reply.rows(88, &p, &mut vec![]).join("\n"));
        assert!(closed.contains("› 4 tools"), "{closed}");
        assert!(closed.contains("✓ checked · "), "{closed}");
        assert!(!closed.contains("failed"), "it was put right: {closed}");
        reply.activate(Action::Tools);
        let rows = reply.rows(88, &p, &mut vec![]);
        let open = markdown::clean(&rows.join("\n"));
        for part in [
            "⌄ 4 tools",
            "● edited report.sh:3",
            "+1 −1",
            "◆ ran sh check.sh",
            "failed",
            "│ expected   exit 0, PASS",
            "│ got        exit 1, FAIL: expected 60, got 29",
            "│ report.sh",
            "│ 2  # Prints the total.",
            "│ 3  awk '{ total += $2 + $3 } END { print total }' prices.csv",
            "│ I added the quantity where I should have multiplied by it.",
            "● ran sh check.sh",
            "passed",
        ] {
            assert!(open.contains(part), "{part:?} is missing from\n{open}");
        }
        let wide = markdown::clean(&reply.rows(240, &p, &mut vec![]).join("\n"));
        let note = wide.lines().find(|row| row.contains("+1 −1")).unwrap();
        assert_eq!(note.width(), theme::margin(240) + NOTE_EDGE, "{note:?}");
        let marked = format!(
            "\x1b[1;{};{}m$2 + $3\x1b[0m",
            theme::MARK.fg(),
            theme::MARK_BACK.bg()
        );
        assert!(rows.join("\n").contains(&marked), "{rows:?}");
        for columns in [10, 24, 40, 61, 88, 200] {
            for mode in [ToolView::Compact, ToolView::Full] {
                let mut reply = Reply::new(story(), mode);
                if mode == ToolView::Compact {
                    reply.activate(Action::Tools);
                }
                for row in reply.rows(columns, &p, &mut vec![]) {
                    assert!(
                        markdown::clean(&row).width() < columns,
                        "{columns}: {row:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_long_result_previews_five_lines_then_shows_the_rest() {
        let output = (1..=9).map(|n| format!("line {n}\n")).collect::<String>();
        let events = vec![
            step_start_event(0, "read", "notes.txt", None),
            step_end(0, "read", StepStatus::Ok, &output, None),
        ];
        let p = Paint { on: false };
        let mut reply = Reply::new(events, ToolView::Compact);
        reply.activate(Action::Tools);
        reply.activate(Action::Tool(0));
        let mut buttons = vec![];
        let short = reply.rows(88, &p, &mut buttons);
        assert!(short.join("\n").contains("show 4 more lines"));
        // No gap between a command and its output, nor after its verb.
        let at = short
            .iter()
            .position(|row| row.contains("notes.txt"))
            .unwrap();
        assert!(short[at].contains("● read notes.txt"), "{short:?}");
        assert!(short[at + 1].contains("│ line 1"), "{short:?}");
        assert!(!short.join("\n").contains("line 6"));
        let at = buttons
            .iter()
            .find(|(_, a)| *a == Action::Output(0))
            .unwrap()
            .0;
        assert!(short[at].contains("show 4 more lines"), "{short:?}");
        reply.activate(Action::Output(0));
        let long = reply.rows(88, &p, &mut vec![]).join("\n");
        assert!(long.contains("line 9") && long.contains("show less"));
    }

    #[test]
    fn rows_use_exact_results_and_exclude_nonexecutions_and_notices() {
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
            events.push(step_start_event(idx, tool, &format!("command-{i}"), None));
            events.push(step_end(
                idx,
                tool,
                status,
                &format!("row-{i}\n  漢字\x1b[2J\n{}", "output\n".repeat(90)),
                None,
            ));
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
            assert!(render(&r).contains("› 3 tools · 1 denied") && !render(&r).contains("ran "));
            r.activate(Action::Tools);
            let list = render(&r);
            assert_eq!(list.matches("ran ").count(), 2);
            assert!(
                list.contains("× read ") && !list.contains("command-3"),
                "{list}"
            );
            assert!(!list.contains("row-0") && !list.contains("notice"));
            r.activate(Action::Tool(0));
            let one = render(&r);
            assert!(one.contains("· failed") && one.contains("row-0") && !one.contains("row-1"));
            r.activate(Action::Tool(1));
            let preview = render(&r);
            assert!(preview.matches("output").count() < 180);
            assert!(preview.contains("show "));
            r.activate(Action::Output(0));
            r.activate(Action::Output(1));
            let both = render(&r);
            assert!(both.contains("· ok") && both.contains("· failed"));
            assert_eq!(both.matches("output").count(), 180);
            r.activate(Action::Tool(2));
            r.activate(Action::Output(2));
            let both = render(&r);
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
