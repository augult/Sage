use super::approval::{Approval, operation};
use super::{Paint, Shared, markdown, theme};
use crate::{Printer, goal_line};
use reedline::RepaintSignal;
use sage_core::events::{Channel, EventKind, FinishStatus, GoalState};
use sage_core::harness::Harness;
use std::collections::VecDeque;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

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

pub(super) struct Running {
    pub approval: Option<Approval>,
    pub stopping: bool,
    pub steering: bool,
    pub note: Option<String>,
    pub warning: Option<String>,
    pub phase: &'static str,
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

    pub fn draw(
        &mut self,
        columns: usize,
        rows: usize,
        queued: usize,
        paused: bool,
        paint: &Paint,
    ) -> RunRows {
        let mut display = RunRows::default();
        let lines = &mut display.below;
        let phase = if self.steering {
            "stopping to steer".to_owned()
        } else if self.stopping {
            "stopping".to_owned()
        } else if self.approval.is_some() {
            "waiting for approval".to_owned()
        } else {
            self.phase.to_lowercase()
        };
        let indent = theme::indent(columns);
        // Text under the list lines up with the answer.
        let under = format!("{indent}   ");
        let queue = if paused && queued > 0 {
            format!("{queued} queued (paused)")
        } else {
            format!("{queued} queued")
        };
        let marker = self.spinner().unwrap_or('…');
        let mut label = format!("  {phase} · {}s", self.elapsed.as_secs());
        if queued > 0 {
            label.push_str(&format!(" · {queue}"));
        }
        let limit = columns.saturating_sub(1);
        if let Some(approval) = self.approval.as_mut().filter(|_| !self.stopping) {
            let available = rows.saturating_sub(usize::from(queued > 0) + usize::from(rows >= 14));
            // The request keeps its own margin of two cells.
            let shift = " ".repeat(theme::margin(columns).saturating_sub(2));
            lines.extend(
                approval
                    .render(columns - shift.len(), available, paint)
                    .into_iter()
                    .map(|line| format!("{shift}{line}")),
            );
            if queued > 0 {
                lines.push(format!("{indent}{}", paint.dim(&queue)));
            }
        } else {
            let room = limit.saturating_sub(indent.len() + 1);
            display.phase = Some(format!(
                "{indent}{}{}",
                theme::tint(paint, theme::SAGE, &marker.to_string()),
                theme::tint(paint, theme::DIM, markdown::clip(&label, room))
            ));
        }
        let room = limit.saturating_sub(under.len());
        if let Some(warning) = &self.warning {
            let warning = markdown::clip(warning.trim_start(), room);
            lines.push(format!(
                "{under}{}",
                theme::tint(paint, theme::AMBER, warning)
            ));
        } else if let Some(note) = &self.note
            && rows >= 15
            && self.approval.is_none()
        {
            let note = markdown::clip(note.trim_start(), room);
            lines.push(format!("{under}{}", theme::tint(paint, theme::DIM, note)));
        }
        if rows >= 14 {
            lines.push(String::new());
        }
        display
    }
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
                changed |= ui.view.lock().unwrap().timeline.record(ev);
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
            run.draw(48, 16, 0, false, &Paint { on: false })
                .below
                .join(" ")
                .contains("F5 allow")
        );

        run.approval = None;
        run.stopping = true;
        assert_eq!(run.spinner(), None);
        assert!(!run.tick(Duration::from_millis(3300)));
        assert!(run.tick(Duration::from_secs(4)));
        assert!(
            run.draw(48, 16, 0, false, &Paint { on: false })
                .phase
                .unwrap()
                .contains("…  stopping · 4s")
        );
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
