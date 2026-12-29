use super::approval::{Approval, operation};
use super::{Paint, Shared, activity, listing, markdown, theme};
use crate::{Printer, goal_line};
use reedline::RepaintSignal;
use sage_core::events::{Channel, EventKind, FinishStatus, GoalState};
use sage_core::harness::Harness;
use sage_core::provider::openai::MAX_RETRIES;
use std::collections::VecDeque;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};
use unicode_width::UnicodeWidthStr;

// A Braille cell is tall and occupies one terminal column in every frame.
const FRAMES: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
const FRAME_MS: u64 = 120;

#[derive(Clone)]
pub(super) struct Controls {
    pub view: Shared,
    pub repaint: RepaintSignal,
    pub done: Arc<AtomicBool>,
}

impl Controls {
    pub fn changed(&self) {
        self.repaint.request_repaint();
    }
}

#[derive(Default)]
pub(super) struct RunRows {
    pub phase: Option<String>,
    pub below: Vec<String>,
}

/// A request that failed and will be sent again.
pub(super) struct Retry {
    pub reason: String,
    pub attempt: u32,
    /// None where Sage was told to never give up.
    pub most: Option<u32>,
    pub at: Instant,
}

impl Retry {
    fn text(&self) -> String {
        let wait = self.at.saturating_duration_since(Instant::now());
        let when = if wait.is_zero() {
            "trying again now".to_owned()
        } else {
            format!("trying again in {}s", wait.as_millis().div_ceil(1000))
        };
        match self.most {
            Some(most) if self.attempt <= most => format!("{when} · {} of {most}", self.attempt),
            _ => when,
        }
    }
}

/// Queued messages in view; the rest are counted.
const QUEUE_ROWS: usize = 3;

pub(super) struct Running {
    pub approval: Option<Approval>,
    pub stopping: bool,
    pub steering: bool,
    pub note: Option<String>,
    pub warning: Option<String>,
    pub phase: &'static str,
    /// The step at work: what it does, and with what.
    pub doing: Option<(String, String)>,
    pub retry: Option<Retry>,
    elapsed: Duration,
}

impl Running {
    pub fn new() -> Self {
        Self {
            approval: None,
            stopping: false,
            steering: false,
            note: None,
            warning: None,
            phase: "Starting",
            doing: None,
            retry: None,
            elapsed: Duration::ZERO,
        }
    }

    pub fn spinner(&self) -> Option<char> {
        if self.stopping || self.approval.is_some() {
            return None;
        }
        let frame = self.elapsed.as_millis() / u128::from(FRAME_MS);
        Some(FRAMES[(frame % FRAMES.len() as u128) as usize])
    }

    pub(super) fn tick(&mut self, elapsed: Duration) -> bool {
        let old_frame = self.spinner();
        let same_second = self.elapsed.as_secs() == elapsed.as_secs();
        self.elapsed = elapsed;
        self.spinner() != old_frame || (self.approval.is_none() && !same_second)
    }

    /// How it stands, for the panel.
    pub fn live(&self) -> super::panel::Live {
        super::panel::Live {
            status: if self.stopping {
                "stopping"
            } else if self.approval.is_some() {
                "waiting for you"
            } else if self.retry.is_some() {
                "retrying"
            } else {
                "working"
            },
            elapsed_ms: u64::try_from(self.elapsed.as_millis()).unwrap_or(u64::MAX),
        }
    }

    /// The line that says what Sage is at.
    fn at_work(&self, columns: usize, paint: &Paint) -> String {
        let indent = theme::indent(columns);
        let room = columns.saturating_sub(indent.len() + 3);
        let marker = self.spinner().unwrap_or('…').to_string();
        let marker = theme::tint(paint, theme::SAGE, &marker);
        let time = format!(" · {}s", self.elapsed.as_secs());
        let text = if self.stopping {
            let what = if self.steering {
                "stopping to steer"
            } else {
                "stopping"
            };
            let label = format!("{what}{time}");
            theme::tint(paint, theme::DIM, markdown::clip(&label, room))
        } else if let Some(retry) = &self.retry {
            let when = format!(" · {}", retry.text());
            if retry.reason.width() + when.width() <= room {
                format!(
                    "{}{}",
                    theme::tint(paint, theme::AMBER, &retry.reason),
                    theme::tint(paint, theme::DIM, &when)
                )
            } else {
                theme::tint(paint, theme::AMBER, &theme::fit(&retry.reason, room))
            }
        } else if let Some((verb, target)) = self
            .doing
            .as_ref()
            .filter(|(verb, _)| verb.width() + time.width() + 12 <= room)
        {
            let target = theme::fit(target, room - verb.width() - time.width() - 1);
            format!(
                "{} {}{}",
                theme::tint(paint, theme::BODY, verb),
                theme::tint(paint, theme::MUTED, &target),
                theme::tint(paint, theme::DIM, &time)
            )
        } else {
            let label = format!("{}{time}", self.phase);
            theme::tint(paint, theme::DIM, markdown::clip(&label, room))
        };
        format!("{indent}{marker} {text}")
    }

    pub fn draw(&mut self, columns: usize, rows: usize, paint: &Paint) -> RunRows {
        let mut display = RunRows::default();
        // Text under the list lines up with the answer.
        let under = format!("{}  ", theme::indent(columns));
        if let Some(approval) = self.approval.as_mut().filter(|_| !self.stopping) {
            display.below.extend(approval.render(columns, rows, paint));
        } else {
            display.phase = Some(self.at_work(columns, paint));
        }
        let room = columns.saturating_sub(under.len() + 1);
        if let Some(warning) = &self.warning {
            let warning = markdown::clip(warning.trim_start(), room);
            display.below.push(format!(
                "{under}{}",
                theme::tint(paint, theme::AMBER, warning)
            ));
        } else if let Some(note) = &self.note
            && rows >= 15
            && self.approval.is_none()
        {
            let note = theme::fit(note.trim_start(), room);
            display
                .below
                .push(format!("{under}{}", theme::tint(paint, theme::DIM, &note)));
        }
        display
    }
}

/// The messages that wait for the run to end, in the order they will be sent.
pub(super) fn queue_rows(
    queue: &[String],
    paused: bool,
    columns: usize,
    most: usize,
    paint: &Paint,
) -> Vec<String> {
    let most = most.min(QUEUE_ROWS);
    if queue.is_empty() || most == 0 {
        return Vec::new();
    }
    let indent = theme::indent(columns);
    let bar = theme::tint(paint, theme::DIM, "▎");
    let room = columns.saturating_sub(indent.len() + 3).max(1);
    let shown = if queue.len() > most {
        most - 1
    } else {
        queue.len()
    };
    let mut rows: Vec<String> = queue[..shown]
        .iter()
        .enumerate()
        .map(|(i, text)| {
            let state = match (paused, i) {
                (true, _) => "paused",
                (_, 0) => "next",
                _ => "queued",
            };
            let text = listing::inline(text);
            let noted = room >= state.len() + 15;
            let text = theme::fit(&text, room - if noted { state.len() + 3 } else { 0 });
            let state = if noted {
                format!("   {state}")
            } else {
                String::new()
            };
            format!(
                "{indent}{bar} {}{}",
                theme::tint(paint, theme::MUTED, &text),
                theme::tint(paint, theme::DIM, &state)
            )
        })
        .collect();
    if queue.len() > shown {
        let more = if shown == 0 {
            format!("{} queued", queue.len())
        } else {
            format!("{} more queued", queue.len() - shown)
        };
        rows.push(format!(
            "{indent}{bar} {}",
            theme::tint(paint, theme::DIM, &theme::fit(&more, room))
        ));
    }
    rows
}

/// The run is not eligible for a follow-up until the harness has persisted idle
/// and emitted Finish (or a synchronous local goal result).
pub(super) enum Outcome {
    Finished(FinishStatus),
    Goal(String),
    Closed,
}

fn publish(ui: &Controls, lines: Vec<String>) {
    if lines.is_empty() {
        return;
    }
    let mut view = ui.view.lock().unwrap();
    for line in lines {
        view.timeline.output(line);
    }
    ui.changed();
}

pub(super) async fn watch(
    h: Harness,
    id: String,
    after: u64,
    ui: Controls,
    verbose: bool,
    progress: bool,
    color: bool,
) -> Outcome {
    let outcome = follow(&h, &id, after, &ui, verbose, progress, color).await;
    ui.done.store(true, Ordering::Release);
    outcome
}

async fn follow(
    h: &Harness,
    id: &str,
    after: u64,
    ui: &Controls,
    verbose: bool,
    progress: bool,
    color: bool,
) -> Outcome {
    let Ok((backlog, mut rx)) = h.subscribe_since(id, after) else {
        return Outcome::Closed;
    };
    let mut pending = VecDeque::from(backlog);
    let mut last = after;
    let mut printer = Printer {
        paint: Paint { on: color },
        verbose,
        pending: None,
        width: 0,
    };
    let endless = h.state().auto_retry;
    let started = Instant::now();
    let mut tick = tokio::time::interval(Duration::from_millis(FRAME_MS));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        while let Some(ev) = pending.pop_front() {
            if ev.seq != 0 && ev.seq <= last {
                continue;
            }
            if !ev.kind.transient() {
                last = last.max(ev.seq);
            }
            let mut changed = false;
            {
                let mut view = ui.view.lock().unwrap();
                if let EventKind::Delta {
                    channel: Channel::Reasoning,
                    text,
                    ..
                } = &ev.kind
                {
                    view.timeline.think(text);
                }
                let Some(run) = &mut view.running else {
                    return Outcome::Closed;
                };
                let phase = match &ev.kind {
                    EventKind::TurnStart { .. } => "Thinking",
                    EventKind::Delta {
                        channel: Channel::Content,
                        ..
                    } => "Writing",
                    EventKind::StepStart { .. } | EventKind::StepEnd { .. } => "Working",
                    EventKind::Retry { .. } => "Retrying",
                    _ => run.phase,
                };
                if run.phase != phase {
                    run.phase = phase;
                    changed = true;
                }
                match &ev.kind {
                    EventKind::Retry {
                        attempt,
                        wait_ms,
                        reason,
                        ..
                    } => {
                        run.retry = Some(Retry {
                            reason: activity::retry_reason(reason),
                            attempt: *attempt,
                            most: (!endless).then_some(MAX_RETRIES),
                            at: Instant::now() + Duration::from_millis(*wait_ms),
                        });
                        changed = true;
                    }
                    EventKind::TurnStart { .. }
                    | EventKind::Delta { .. }
                    | EventKind::Model { .. }
                    | EventKind::StepStart { .. }
                        if run.retry.is_some() =>
                    {
                        run.retry = None;
                        changed = true;
                    }
                    _ => {}
                }
                match &ev.kind {
                    EventKind::ApprovalResolved { id, .. }
                        if run.approval.as_ref().is_some_and(|p| p.id == *id) =>
                    {
                        run.approval = None;
                        changed = true;
                    }
                    EventKind::Model { content, calls, .. }
                        if progress
                            && !calls.is_empty()
                            && !content.contains("<tool_call>")
                            && !calls.iter().any(|call| call.id.starts_with("text_")) =>
                    {
                        let escaped = markdown::clean(content);
                        let note = escaped.lines().find(|line| !line.trim().is_empty());
                        run.note = note.map(|line| format!("  {}", line.trim()));
                        changed = true;
                    }
                    _ => {}
                }
            }

            match &ev.kind {
                EventKind::Finish { status, .. } => {
                    let status = *status;
                    ui.view.lock().unwrap().timeline.record(ev);
                    return Outcome::Finished(status);
                }
                EventKind::Goal {
                    state: state @ (GoalState::Shown | GoalState::Cleared),
                    text,
                    detail,
                } => {
                    return Outcome::Goal(goal_line(*state, text, detail));
                }
                EventKind::Approval {
                    id,
                    turn,
                    tool,
                    summary,
                    reason,
                } => {
                    let mut view = ui.view.lock().unwrap();
                    let body = operation(view.timeline.live_events(), *turn, tool, summary);
                    if let Some(run) = &mut view.running {
                        run.warning = None;
                        run.approval = Some(Approval::new(*id, tool, summary, reason, body));
                        changed = true;
                    }
                }
                // The decision is already part of the Activity record. Do not print a
                // second, permanent prompt or push the question out of the repaintable area.
                EventKind::ApprovalResolved { .. } => {}
                EventKind::Model { reasoning, .. } if verbose && !reasoning.trim().is_empty() => {
                    let cleaned = markdown::clean(reasoning.trim());
                    publish(ui, vec![crate::indent(&cleaned, "    ~ ", 14)]);
                }
                EventKind::Model { .. } => {}
                _ if verbose
                    && !ev.kind.transient()
                    && !matches!(
                        &ev.kind,
                        EventKind::User { .. }
                            | EventKind::SessionStart { .. }
                            | EventKind::Question { .. }
                            | EventKind::Error { .. }
                    ) =>
                {
                    let mut lines = Vec::new();
                    printer.emit(&ev, |line| lines.push(markdown::clean(&line.to_string())));
                    publish(ui, lines);
                }
                _ => {}
            }
            if !ev.kind.transient() {
                let mut view = ui.view.lock().unwrap();
                changed |= view.panel.hear(&ev);
                changed |= view.timeline.record(ev);
                let doing = activity::doing(view.timeline.live_events());
                if let Some(run) = &mut view.running {
                    changed |= run.doing != doing;
                    run.doing = doing;
                }
            }
            if changed {
                ui.changed();
            }
        }
        tokio::select! {
            result = rx.recv() => match result {
                Ok(ev) => pending.push_back(ev),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    if let Ok(backlog) = h.events_since(id, last) {
                        pending.extend(backlog);
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return Outcome::Closed,
            },
            _ = tick.tick() => {
                let repaint = ui.view.lock().unwrap().running.as_mut()
                    .is_some_and(|run| run.tick(started.elapsed()));
                if repaint {
                    ui.changed();
                }
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Queued {
    Message(String),
    Command(String),
}

#[derive(Default)]
pub(super) struct FollowUps {
    items: VecDeque<(Queued, bool)>,
    pub session: Option<String>,
    pub paused: bool,
}

impl FollowUps {
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// What waits, in the order it will be sent.
    pub fn texts(&self) -> Vec<String> {
        self.items
            .iter()
            .map(|(item, _)| match item {
                Queued::Message(text) | Queued::Command(text) => text.clone(),
            })
            .collect()
    }

    pub fn push(&mut self, item: Queued, steer: bool) {
        if steer {
            self.items.push_front((item, true));
        } else {
            self.items.push_back((item, false));
        }
    }

    pub fn ready(&self) -> bool {
        self.items
            .front()
            .is_some_and(|(_, steer)| *steer || !self.paused)
    }

    pub fn pop(&mut self) -> Option<Queued> {
        self.ready().then(|| self.items.pop_front().unwrap().0)
    }

    pub fn hold(&mut self) {
        self.paused = true;
        for (_, steer) in &mut self.items {
            *steer = false;
        }
    }

    pub fn restore(&mut self, item: Queued) {
        self.hold();
        self.items.push_front((item, false));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spinner_ticks_in_single_cells_only_when_actively_running() {
        use unicode_width::UnicodeWidthChar;
        assert!(FRAMES.iter().all(|c| c.width() == Some(1)));
        let mut run = Running::new();
        assert_eq!(run.spinner(), Some(FRAMES[0]));
        assert!(!run.tick(Duration::from_millis(FRAME_MS - 1)));
        assert!(run.tick(Duration::from_millis(FRAME_MS)));
        assert_eq!(run.spinner(), Some(FRAMES[1]));
        assert!(run.tick(Duration::from_millis(FRAME_MS * FRAMES.len() as u64)));
        assert_eq!(run.spinner(), Some(FRAMES[0]));

        run.approval = Some(Approval::new(
            1,
            "write",
            "fixture",
            "fixture",
            String::new(),
        ));
        assert_eq!(run.spinner(), None);
        assert!(!run.tick(Duration::from_secs(3)));
        assert!(
            run.draw(48, 16, &Paint { on: false })
                .below
                .join(" ")
                .contains("[F5] allow")
        );

        run.approval = None;
        run.stopping = true;
        assert_eq!(run.spinner(), None);
        assert!(!run.tick(Duration::from_millis(3300)));
        assert!(run.tick(Duration::from_secs(4)));
        assert!(
            run.draw(48, 16, &Paint { on: false })
                .phase
                .unwrap()
                .contains("… stopping · 4s")
        );
    }

    #[test]
    fn the_busy_line_names_the_step_and_a_retry_its_reason() {
        let p = Paint { on: false };
        let mut run = Running::new();
        run.tick(Duration::from_secs(5));
        run.phase = "Working";
        run.doing = Some(("running".into(), "python3 -m unittest -q".into()));
        assert!(
            run.at_work(88, &p)
                .ends_with("running python3 -m unittest -q · 5s")
        );
        for columns in 4..88 {
            assert!(run.at_work(columns, &p).width() < columns);
        }
        run.retry = Some(Retry {
            reason: "cannot reach 127.0.0.1:8799".into(),
            attempt: 3,
            most: Some(4),
            at: Instant::now() + Duration::from_millis(3500),
        });
        assert!(
            run.at_work(88, &p)
                .ends_with("cannot reach 127.0.0.1:8799 · trying again in 4s · 3 of 4")
        );
        for columns in 4..88 {
            assert!(run.at_work(columns, &p).width() < columns);
        }
    }

    #[test]
    fn queued_messages_are_listed_in_the_order_they_go() {
        let p = Paint { on: false };
        let queue: Vec<String> = ["Check the README", "And the\ndocs", "third", "fourth"]
            .map(String::from)
            .into();
        assert_eq!(
            queue_rows(&queue[..2], false, 88, 9, &p),
            ["   ▎ Check the README   next", "   ▎ And the docs   queued"]
        );
        assert_eq!(
            queue_rows(&queue, true, 88, 9, &p),
            [
                "   ▎ Check the README   paused",
                "   ▎ And the docs   paused",
                "   ▎ 2 more queued"
            ]
        );
        assert_eq!(queue_rows(&queue, false, 88, 1, &p), ["   ▎ 4 queued"]);
        for columns in 4..60 {
            let rows = queue_rows(&queue, false, columns, 9, &p);
            assert!(rows.iter().all(|row| row.width() < columns), "{rows:?}");
        }
    }

    #[test]
    fn steering_precedes_ordinary_followups_and_stop_holds_them_all() {
        let mut q = FollowUps {
            paused: true,
            ..Default::default()
        };
        q.push(Queued::Message("first".into()), false);
        q.push(Queued::Command("/effort high".into()), false);
        q.push(Queued::Message("second".into()), false);
        q.push(Queued::Message("steer".into()), true);
        assert_eq!(q.pop(), Some(Queued::Message("steer".into())));
        assert!(!q.ready());
        q.push(Queued::Message("steer2".into()), true);
        q.hold();
        assert_eq!(q.len(), 4);
        assert_eq!(q.pop(), None);
        q.paused = false;
        assert_eq!(q.pop(), Some(Queued::Message("steer2".into())));
        assert_eq!(q.pop(), Some(Queued::Message("first".into())));
        assert_eq!(q.pop(), Some(Queued::Command("/effort high".into())));
        assert_eq!(q.pop(), Some(Queued::Message("second".into())));
    }
}
