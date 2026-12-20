//! One disclosure per completed user request. Reconstruct older ones from the
//! existing Sage event stream, without maintaining a second copy of the session.
use super::{ACCENT, Paint, markdown, rounded_box};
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
    approved: usize,
    denied: usize,
    denied_this_step: bool,
    failed: usize,
    notices: usize,
    checks: usize,
}

impl Counts {
    pub fn record(&mut self, kind: &EventKind) {
        match kind {
            EventKind::ApprovalResolved { allow: true, .. } => self.approved += 1,
            EventKind::ApprovalResolved { allow: false, .. } => {
                self.denied += 1;
                self.denied_this_step = true;
            }
            EventKind::StepStart { .. } => self.denied_this_step = false,
            EventKind::StepEnd { tool, status, .. } => {
                // Skipped requests, decisions and a final report aren't tool executions.
                if matches!(status, StepStatus::Skipped | StepStatus::Denied) {
                    if *status != StepStatus::Denied || !self.denied_this_step {
                        self.notices += 1;
                    }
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
        if self.denied > 0 {
            parts.push(format!("{} denied", self.denied));
        }
        if self.approved > 0 {
            parts.push(format!("{} approved", self.approved));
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

fn header(events: &[Event], width: usize, p: &Paint, live: bool, open: bool) -> String {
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
    let (arrow, key, action) = if !live {
        ("▸", "Ctrl+O", "latest activity")
    } else if open {
        ("▾", "Ctrl+O", "to close")
    } else {
        ("▸", "Ctrl+O", "to open")
    };
    let long = format!("  {key} {action}");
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
            format!("{head} · {}", compact_evidence(evidence))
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

/// Keep the visible answer as wrapped rows: the prompt's height check and its
/// rendering share the same work, even while a different Activity page is open.
#[derive(Default)]
pub(super) struct AnswerCache(Option<(usize, Vec<String>)>);

impl AnswerCache {
    pub fn rows(&mut self, events: &[Event], columns: usize, p: &Paint) -> &[String] {
        let width = answer_width(columns);
        if self.0.as_ref().is_none_or(|(w, _)| *w != width) {
            self.0 = Some((width, answer(events, width, p)));
        }
        &self.0.as_ref().expect("width was just populated").1
    }
}

/// Activity for a completed reply is immutable. Keep one width's wrapped rows
/// so PageUp/PageDown render a slice instead of re-wrapping the whole reply.
#[derive(Default)]
pub(super) struct DetailCache(Option<(usize, Vec<String>)>);

impl DetailCache {
    fn get(&mut self, events: &[Event], width: usize, p: &Paint, verbose: bool) -> &[String] {
        if self.0.as_ref().is_none_or(|(w, _)| *w != width) {
            self.0 = Some((width, details(events, width, p, verbose)));
        }
        &self.0.as_ref().expect("width was just populated").1
    }
}

pub(super) struct PageView<'a> {
    pub room: usize,
    pub index: &'a mut usize,
    pub cache: &'a mut DetailCache,
    pub verbose: bool,
}

fn answer_width(columns: usize) -> usize {
    columns.saturating_sub(4).clamp(1, 112)
}

pub(super) fn print_reply(events: &[Event], width: usize, p: &Paint) {
    let body = answer(events, answer_width(width), p);
    eprintln!(
        "{}",
        reply_block(events, width, p, &body, false, None, false)
    );
}

pub(super) fn reply_block(
    events: &[Event],
    width: usize,
    p: &Paint,
    body: &[String],
    live: bool,
    pager: Option<PageView<'_>>,
    recent_question: bool,
) -> String {
    let room = width.saturating_sub(4).max(1);
    let mut lines = vec![format!(
        "  {}",
        header(events, room, p, live, pager.is_some())
    )];
    if let Some(pager) = pager {
        if pager.room >= 2 {
            let width = if recent_question {
                width.min(48)
            } else {
                width
            };
            lines.extend(boxed_page(events, width, p, pager));
        } else if recent_question && pager.room == 1 && width >= 24 {
            let inner = width.min(48).saturating_sub(7);
            let line = compact_page(events, inner, p, pager);
            lines.extend(
                rounded_box(vec![(markdown::clean(&line), line)], inner, p)
                    .into_iter()
                    .map(|row| format!("  {row}")),
            );
        } else {
            lines.push(format!("  {}", compact_page(events, room, p, pager)));
        }
    }
    if !recent_question || lines.len() == 1 {
        lines.push(String::new());
    }
    lines.extend(body.iter().map(|line| format!("  {line}")));
    lines.join("\n")
}

fn boxed_page(
    events: &[Event],
    width: usize,
    p: &Paint,
    PageView {
        room: detail_room,
        index: page,
        cache,
        verbose,
    }: PageView<'_>,
) -> Vec<String> {
    // Match the info banner's width and leave the terminal's final column
    // untouched. A narrow or tall history entry wraps inside its box.
    let inner = width.saturating_sub(3).min(78).saturating_sub(4);
    let log = cache.get(events, inner, p, verbose);
    let fallback;
    let log = if log.is_empty() {
        fallback = [p.dim("No activity details.")];
        &fallback
    } else {
        log
    };
    let per_page = if log.len() > detail_room {
        detail_room - 1
    } else {
        detail_room
    };
    let pages = log.len().div_ceil(per_page);
    *page = (*page).min(pages - 1);
    let offset = *page * per_page;
    let mut rows = log[offset..log.len().min(offset + per_page)]
        .iter()
        .map(|painted| (markdown::clean(painted), painted.clone()))
        .collect::<Vec<_>>();
    if pages > 1 {
        let label = format!("{}/{} · PgUp/PgDn", *page + 1, pages);
        let label = if label.width() <= inner {
            label
        } else {
            format!("{}/{} PgUp/Dn", *page + 1, pages)
        };
        rows.push((label.clone(), p.dim(&label)));
    }
    rounded_box(rows, inner, p)
        .into_iter()
        .map(|row| format!("  {row}"))
        .collect()
}

/// A normal-screen disclosure for a reply whose answer has already left the
/// live viewport. Never replay any answer or replace the user's draft.
pub(super) fn preview(events: &[Event], width: usize, p: &Paint, pager: PageView<'_>) -> String {
    let width = width.saturating_sub(1);
    if width < 22 || pager.room < 2 {
        return compact_page(events, width, p, pager);
    }
    let heading = "  ▾ Latest Activity";
    let hint = format!("{heading}  Ctrl+O to close");
    let title = if hint.width() <= width {
        &hint
    } else {
        heading
    };
    let mut lines = vec![p.dim(markdown::clip(title, width))];
    lines.extend(boxed_page(events, width + 1, p, pager));
    lines.join("\n")
}

fn compact_page(events: &[Event], width: usize, p: &Paint, pager: PageView<'_>) -> String {
    let log = pager.cache.get(events, width.max(1), p, pager.verbose);
    let page = pager.index;
    if log.is_empty() {
        return p.dim(markdown::clip("Activity · no details", width));
    }
    *page = (*page).min(log.len() - 1);
    let item = markdown::clean(&log[*page]);
    let line = format!("Activity {}/{} · {}", *page + 1, log.len(), item.trim());
    p.dim(markdown::clip(&line, width))
}

/// Legacy history command; the current reply does not need a command.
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
    let log = details(events, room, p, verbose);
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
    fn cached_answer_reuses_rows_at_same_effective_width_and_rewraps_after_resize() {
        let p = Paint { on: true };
        let events = [Event {
            seq: 1,
            ts: 1,
            kind: EventKind::Finish {
                status: FinishStatus::Done,
                summary: "A **styled** answer includes a long line, wide characters (日本語), and emoji 👩‍💻.".into(),
                verified: true,
                evidence: String::new(),
            },
        }];
        let mut cache = AnswerCache::default();
        let first = cache.rows(&events, 120, &p);
        let ptr = first.as_ptr();
        assert_eq!(first, answer(&events, 112, &p));
        assert_eq!(cache.rows(&events, 180, &p).as_ptr(), ptr);
        let narrow = cache.rows(&events, 40, &p);
        assert!(narrow.len() > 1);
        assert_eq!(narrow, answer(&events, 36, &p));
        assert_eq!(cache.rows(&events, 120, &p), answer(&events, 112, &p));
    }

    #[test]
    fn rounded_preview_has_one_border_and_aligned_edges_at_narrow_width() {
        let p = Paint { on: true };
        let events = [
            note("漢字 👩‍💻 e\u{301} turned off"),
            note("this second note fills the preview"),
        ];
        let body = AnswerCache::default().rows(&events, 24, &p).to_vec();
        let open = reply_block(
            &events,
            24,
            &p,
            &body,
            true,
            Some(PageView {
                room: 2,
                index: &mut 0,
                cache: &mut DetailCache::default(),
                verbose: false,
            }),
            false,
        );
        let plain_rows: Vec<_> = open.lines().map(markdown::clean).collect();
        assert!(plain_rows[0].contains("2 notices"));
        assert!(plain_rows[1].starts_with("  ╭") && plain_rows[1].ends_with('╮'));
        assert!(plain_rows[2].contains("漢字") && plain_rows[2].starts_with("  │"));
        assert!(plain_rows[3].contains("PgUp"));
        assert!(plain_rows[4].starts_with("  ╰") && plain_rows[4].ends_with('╯'));
        assert!(plain_rows[1..5].iter().all(|row| row.width() == 23));
        assert!(open.contains(&format!("\x1b[38;5;{ACCENT}m╭")));
        let closed = reply_block(&events, 24, &p, &body, true, None, false);
        assert!(closed.contains("2 notices") && !closed.contains('╭'));
    }

    #[test]
    fn every_activity_row_is_reachable_without_a_command() {
        let p = Paint { on: false };
        let events = (1..=7)
            .map(|i| note(&format!("activity item {i}")))
            .collect::<Vec<_>>();
        let mut viewed = Vec::new();
        let mut cache = DetailCache::default();
        for requested in 0..4 {
            let mut page = requested;
            let block = preview(
                &events,
                54,
                &p,
                PageView {
                    room: 3,
                    index: &mut page,
                    cache: &mut cache,
                    verbose: false,
                },
            );
            let mut same_page = requested;
            let fresh = preview(
                &events,
                54,
                &p,
                PageView {
                    room: 3,
                    index: &mut same_page,
                    cache: &mut DetailCache::default(),
                    verbose: false,
                },
            );
            assert_eq!(block, fresh);
            assert_eq!(page, requested);
            assert!(block.contains(&format!("{}/4 · PgUp/PgDn", page + 1)));
            assert!(!block.contains("/details"));
            viewed.push(block);
        }
        for i in 1..=7 {
            assert_eq!(
                viewed
                    .iter()
                    .filter(|x| x.contains(&format!("activity item {i}")))
                    .count(),
                1
            );
        }
        let mut page = usize::MAX;
        assert!(
            preview(
                &events,
                54,
                &p,
                PageView {
                    room: 3,
                    index: &mut page,
                    cache: &mut cache,
                    verbose: false,
                },
            )
            .contains("activity item 7")
        );
        let narrow = preview(
            &events,
            16,
            &p,
            PageView {
                room: 1,
                index: &mut 0,
                cache: &mut cache,
                verbose: false,
            },
        );
        let fresh = preview(
            &events,
            16,
            &p,
            PageView {
                room: 1,
                index: &mut 0,
                cache: &mut DetailCache::default(),
                verbose: false,
            },
        );
        assert_eq!(narrow, fresh);
        assert_eq!(page, 3);
        let historical = inline_block(&events, 1, 3, 80, &p, false);
        assert!(
            historical.contains("Activity · reply 1/3") && historical.contains("activity item 7")
        );
    }
}
