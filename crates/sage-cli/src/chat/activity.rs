//! One disclosure per completed user request. Reconstruct older ones from the
//! existing Sage event stream, without maintaining a second copy of the session.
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

#[derive(Default)]
pub(super) struct Counts {
    calls: usize,
    failed: usize,
    notices: usize,
    checks: usize,
}

impl Counts {
    pub fn record(&mut self, kind: &EventKind) {
        match kind {
            EventKind::StepEnd { tool, status, .. } => {
                // Skipped requests, decisions and a final report aren't tool executions.
                if matches!(status, StepStatus::Skipped | StepStatus::Denied) {
                    self.notices += 1;
                } else {
                    if tool != "ask" && tool != "finish" {
                        self.calls += 1;
                    }
                    if matches!(status, StepStatus::Error | StepStatus::Surprise) {
                        self.failed += 1;
                    }
                }
            }
            EventKind::Note { .. }
            | EventKind::Retry { .. }
            | EventKind::Effort { .. }
            | EventKind::Cache {
                verdict: CacheVerdict::Bust,
                ..
            } => self.notices += 1,
            EventKind::Watch { .. } => self.checks += 1,
            _ => {}
        }
    }

    pub fn description(&self) -> String {
        let mut parts = Vec::new();
        if self.calls > 0 {
            parts.push(format!("Used {}", count(self.calls, "tool")));
        }
        if self.failed > 0 {
            parts.push(format!("{} failed", self.failed));
        }
        if self.checks > 0 {
            parts.push(count(self.checks, "check"));
        }
        if self.notices > 0 {
            parts.push(count(self.notices, "notice"));
        }
        parts.join(" · ")
    }
}

fn count(n: usize, name: &str) -> String {
    format!("{n} {name}{}", if n == 1 { "" } else { "s" })
}

pub(super) fn header(events: &[Event], width: usize, p: &Paint, open: bool) -> String {
    let mut counts = Counts::default();
    for ev in events {
        counts.record(&ev.kind);
    }
    let duration = match (events.first(), events.last()) {
        (Some(a), Some(b)) => fmt_duration(b.ts.saturating_sub(a.ts)),
        _ => String::new(),
    };
    let label = counts.description();
    let label = if label.is_empty() {
        format!("Activity · {duration}")
    } else {
        format!("{label} · {duration}")
    };
    let (arrow, key, action) = if open {
        ("▾", "Esc", "collapse")
    } else {
        ("▸", "Ctrl+O", "expand")
    };
    let long = format!("  {key} to {action}");
    let hint = if width >= 2 + label.width() + long.width() {
        long
    } else if width >= 14 {
        format!("  {key}")
    } else {
        String::new()
    };
    let room = width.saturating_sub(2 + hint.width());
    let label = if label.width() > room && room > 0 {
        format!("{}…", markdown::clip(&label, room - 1))
    } else {
        label
    };
    format!(
        "{} {label}{}",
        p.wrap(&format!("1;38;5;{ACCENT}"), arrow),
        p.dim(&hint)
    )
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

pub(super) fn answer(events: &[Event], width: usize, p: &Paint) -> Vec<String> {
    let mut lines = Vec::new();
    let Some((status, summary, verified, evidence)) = end(events) else {
        return lines;
    };
    let warning = match status {
        FinishStatus::Done if !verified => Some("Unverified"),
        FinishStatus::Yielded
            if !verified && !evidence.is_empty() && evidence != "no changes were made" =>
        {
            Some("Unverified")
        }
        FinishStatus::Stopped => Some("Stopped"),
        FinishStatus::Budget => Some("Budget reached"),
        FinishStatus::Incomplete => Some("Incomplete"),
        FinishStatus::Error => Some("Failed"),
        _ => None,
    };
    if let Some(head) = warning {
        let msg = if evidence.is_empty() || evidence == "no changes were made" {
            head.to_string()
        } else {
            format!("{head} · {evidence}")
        };
        for s in markdown::literal(&msg, width) {
            lines.push(if status == FinishStatus::Error {
                p.red(&s)
            } else {
                p.yellow(&s)
            });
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
    } else if status == FinishStatus::Error {
        lines.extend(markdown::literal(summary, width));
    } else {
        // Finish is the authoritative report, including for a plain Model reply.
        // Never echo that Model event as another answer or cap the answer at 40 lines.
        lines.extend(markdown::render(summary, width, p.on));
    }
    if lines.is_empty() {
        lines.push(p.dim("No response text."));
    }
    lines
}

pub(super) fn print_reply(events: &[Event], width: usize, p: &Paint) {
    let available = width.saturating_sub(4);
    eprintln!("  {}\n", header(events, available, p, false));
    for line in answer(events, available.min(112), p) {
        eprintln!("  {line}");
    }
}

/// A plain-text tool log with styling applied after wrapping. Never parse a tool
/// result or command as Markdown. V includes even successful observations.
pub(super) fn details(events: &[Event], width: usize, p: &Paint, verbose: bool) -> Vec<String> {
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
    for ev in events {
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
                push(
                    "",
                    &format!(
                        "Turn {turn} · {} · {} in ({} cached) · {} out ({} thinking){repaired}",
                        fmt_duration(*ms),
                        k(usage.prompt),
                        pct(usage.cached, usage.prompt),
                        k(usage.output),
                        k(usage.reasoning)
                    ),
                    "36",
                );
                if verbose && !reasoning.trim().is_empty() {
                    push("  ~ ", reasoning.trim(), "2");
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
                    push("    │ ", observation, "2");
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
                ..
            } => push("  ? ", &format!("{tool} {summary} ({reason})"), "33"),
            EventKind::ApprovalResolved { allow, .. } => {
                push("    ", if *allow { "Approved" } else { "Denied" }, "2")
            }
            EventKind::Error { message } => push("  ✗ ", message, "31"),
            EventKind::Stats { stats: now } => stats = Some(now),
            EventKind::Finish { evidence, .. } => push("  ", evidence, "2"),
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
            "2",
        );
    }
    lines
}
