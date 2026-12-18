use super::{LiveReply, Paint, RepaintSignal, Shared, markdown, sent_rows, width};
use crate::{Printer, goal_line};
use reedline::ExternalOutput;
use sage_core::events::{Channel, Event, EventKind, FinishStatus, GoalState};
use sage_core::harness::Harness;
use std::collections::VecDeque;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

/// Output committed above the input by Reedline, never by the event follower.
#[derive(Clone, Default)]
pub(super) struct Transcript(Arc<Mutex<Vec<String>>>);

impl Transcript {
    pub fn push(&self, text: String) {
        self.0.lock().unwrap().push(text);
    }
}

impl ExternalOutput for Transcript {
    fn drain(&mut self) -> std::io::Result<Vec<String>> {
        Ok(std::mem::take(&mut *self.0.lock().unwrap()))
    }
}

#[derive(Clone)]
pub(super) struct Controls {
    pub view: Shared,
    pub repaint: RepaintSignal,
    pub done: Arc<AtomicBool>,
    pub transcript: Transcript,
}

impl Controls {
    pub fn changed(&self) {
        self.repaint.request_repaint();
    }
}

pub(super) struct Running {
    pub question: Option<String>,
    pub approval: Option<u64>,
    pub stopping: bool,
    pub steering: bool,
    pub note: Option<String>,
    pub warning: Option<String>,
    pub phase: &'static str,
    pub seconds: u64,
    pub last_paint: Option<(usize, usize, String)>,
}

impl Running {
    pub fn new(question: Option<String>) -> Self {
        Self {
            question,
            approval: None,
            stopping: false,
            steering: false,
            note: None,
            warning: None,
            phase: "Starting",
            seconds: 0,
            last_paint: None,
        }
    }

    pub fn draw(
        &mut self,
        columns: usize,
        rows: usize,
        queued: usize,
        paused: bool,
        repaint: &RepaintSignal,
        paint: &Paint,
    ) -> (String, bool) {
        if let Some((w, h, painted)) = &self.last_paint
            && (*w, *h) != (columns, rows)
        {
            // Recover the editor's resize anchor using the old printed geometry.
            let prefix = LiveReply::viewport_rows(painted.lines(), columns);
            self.last_paint = None;
            repaint.request_repaint();
            return ("\r\n".repeat(prefix.min(rows.saturating_sub(2))), true);
        }
        let mut lines = self
            .question
            .as_deref()
            .map_or_else(Vec::new, |text| sent_rows(text, columns));
        let phase = if self.steering {
            "Stopping to steer"
        } else if self.stopping {
            "Stopping"
        } else if self.approval.is_some() {
            "Waiting for approval"
        } else {
            self.phase
        };
        let queue = if paused && queued > 0 {
            format!("{queued} queued (paused)")
        } else {
            format!("{queued} queued")
        };
        let label = format!("  {phase} · {}s · {queue}", self.seconds);
        let keys = if self.approval.is_some() && !self.stopping {
            "  F5 allow · F6 deny · Enter queue · F3 steer"
        } else {
            "  Enter queue · F3 steer · Ctrl+C stop"
        };
        let limit = columns.saturating_sub(1);
        lines.push(paint.dim(markdown::clip(&label, limit)));
        lines.push(paint.dim(markdown::clip(keys, limit)));
        if let Some(warning) = &self.warning {
            lines.push(paint.yellow(markdown::clip(warning, limit)));
        } else if let Some(note) = &self.note
            && rows >= 20
            && self.approval.is_none()
        {
            lines.push(paint.dim(markdown::clip(note, limit)));
        }
        let painted = lines.join("\r\n") + "\r\n";
        self.last_paint = Some((columns, rows, painted.clone()));
        (painted, false)
    }
}

/// The run is not eligible for a follow-up until the harness has persisted idle
/// and emitted Finish (or a synchronous local goal result).
pub(super) enum Outcome {
    Finished(Vec<Event>, FinishStatus),
    Goal(String),
    Closed,
}

fn publish(ui: &Controls, lines: Vec<String>) {
    if lines.is_empty() {
        return;
    }
    let question = ui
        .view
        .lock()
        .unwrap()
        .running
        .as_mut()
        .and_then(|run| run.question.take());
    if let Some(question) = question {
        ui.transcript.push(sent_rows(&question, width()).join("\n"));
    }
    for line in lines {
        ui.transcript.push(line);
    }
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
    let mut events = Vec::new();
    let mut last = after;
    let mut printer = Printer {
        paint: Paint { on: color },
        verbose,
        pending: None,
        width: 0,
    };
    let started = Instant::now();
    let mut tick = tokio::time::interval(Duration::from_secs(1));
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
                    EventKind::ApprovalResolved { id, .. } if run.approval == Some(*id) => {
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
                    events.push(ev);
                    return Outcome::Finished(events, status);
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
                    tool,
                    summary,
                    reason,
                    ..
                } => {
                    // The full operation goes in the normal scrollback; approval
                    // never relies on a clipped summary in the live composer.
                    publish(
                        ui,
                        vec![
                            format!(
                                "  Approval needed: {} {}",
                                markdown::clean(tool),
                                markdown::clean(summary)
                            ),
                            format!("  {}", markdown::clean(reason)),
                        ],
                    );
                    if let Some(run) = &mut ui.view.lock().unwrap().running {
                        run.approval = Some(*id);
                        changed = true;
                    }
                }
                EventKind::ApprovalResolved { allow, .. } => publish(
                    ui,
                    vec![format!("  {}", if *allow { "Approved" } else { "Denied" })],
                ),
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
            if changed {
                ui.changed();
            }
            if !ev.kind.transient() {
                events.push(ev);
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
                let mut view = ui.view.lock().unwrap();
                if let Some(run) = &mut view.running {
                    run.seconds = started.elapsed().as_secs();
                }
                ui.changed();
            }
        }
    }
}

#[derive(Default)]
pub(super) struct FollowUps {
    items: VecDeque<(String, bool)>,
    pub session: Option<String>,
    pub paused: bool,
}

impl FollowUps {
    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn push(&mut self, text: String, steer: bool) {
        if steer {
            self.items.push_front((text, true));
        } else {
            self.items.push_back((text, false));
        }
    }

    pub fn ready(&self) -> bool {
        self.items
            .front()
            .is_some_and(|(_, steer)| *steer || !self.paused)
    }

    pub fn pop(&mut self) -> Option<String> {
        self.ready().then(|| self.items.pop_front().unwrap().0)
    }

    pub fn hold(&mut self) {
        self.paused = true;
        for (_, steer) in &mut self.items {
            *steer = false;
        }
    }

    pub fn restore(&mut self, text: String) {
        self.hold();
        self.items.push_front((text, false));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steering_precedes_ordinary_followups_and_stop_holds_them_all() {
        let mut q = FollowUps {
            paused: true,
            ..Default::default()
        };
        q.push("first".into(), false);
        q.push("second".into(), false);
        q.push("steer".into(), true);
        assert_eq!(q.pop().as_deref(), Some("steer"));
        assert!(!q.ready());
        q.push("steer2".into(), true);
        q.hold();
        assert_eq!(q.len(), 3);
        assert_eq!(q.pop(), None);
        q.paused = false;
        assert_eq!(q.pop().as_deref(), Some("steer2"));
        assert_eq!(q.pop().as_deref(), Some("first"));
        assert_eq!(q.pop().as_deref(), Some("second"));
    }
}
