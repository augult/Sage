//! The panel right of the conversation: what the session is, and what it has
//! used so far. The numbers are those of the Economy tab in the desktop app.
use super::theme::{self, Tone};
use super::{Paint, listing, markdown};
use sage_core::events::{Event, EventKind, Stats};
use sage_core::util::{fmt_bytes, fmt_duration};
use sage_core::watches::WatchState;
use unicode_width::UnicodeWidthStr;

/// Narrower than this, the conversation needs the window for itself: beside the
/// panel it keeps the 60 columns that give it the margin of the input under it.
pub(super) const MIN_COLUMNS: usize = 102;
/// Shorter than this, there is nothing to show in it.
const MIN_ROWS: usize = 12;
/// Left of the text: the line, and the space after it.
const EDGE: usize = 3;
/// Rows a note may take.
const NOTE_ROWS: usize = 3;

struct Watch {
    name: String,
    cmd: String,
    state: WatchState,
}

#[derive(Default)]
pub(super) struct Panel {
    pub on: bool,
    /// The session the numbers belong to.
    pub session: Option<String>,
    pub title: String,
    pub status: String,
    /// Folder, model and so on, as the next message finds them.
    pub facts: Vec<(&'static str, String)>,
    pub simulated: bool,
    stats: Stats,
    /// What the session had taken before the run at work.
    before_ms: u64,
    watches: Vec<Watch>,
    notes: Vec<String>,
    /// Rows scrolled past, and the most there are to scroll.
    top: usize,
    most: usize,
    /// The first column of the panel as last drawn.
    left: Option<usize>,
}

/// How a run at work stands, for the first line.
pub(super) struct Live {
    pub status: &'static str,
    pub elapsed_ms: u64,
}

/// The columns the panel takes from a screen of this size, if it fits at all.
pub(super) fn cells(columns: usize, rows: usize) -> Option<usize> {
    (columns >= MIN_COLUMNS && rows >= MIN_ROWS)
        .then(|| EDGE + inside(columns) + theme::margin(columns))
}

fn inside(columns: usize) -> usize {
    (columns / 5).clamp(36, 44)
}

/// The panel as drawn, to stand right of the first rows of a screen.
pub(super) struct Side {
    /// The columns left of it.
    pub main: usize,
    rows: Vec<String>,
    color: bool,
}

impl Side {
    /// `rows`, each `main` cells wide at most, with the panel beside them.
    pub fn beside(&self, rows: &mut [String]) {
        for (row, text) in rows.iter_mut().zip(&self.rows) {
            let pad = self.main.saturating_sub(markdown::clean(row).width());
            row.push_str(&" ".repeat(pad));
            // Whatever a terminal made of the row, the panel starts in its own column.
            if self.color {
                row.push_str(&format!("\x1b[{}G", self.main + 1));
            }
            row.push_str(text);
        }
    }
}

impl Panel {
    /// Starts over with the events of another session, or of none.
    pub fn open(&mut self, session: Option<String>, events: &[Event]) {
        *self = Self {
            on: self.on,
            session,
            ..Self::default()
        };
        for event in events {
            self.hear(event);
        }
    }

    /// The numbers on file. Those of a run at work come with its events.
    pub fn set_stats(&mut self, stats: &Stats) {
        self.stats = stats.clone();
        self.before_ms = stats.elapsed_ms;
    }

    pub fn hear(&mut self, event: &Event) -> bool {
        match &event.kind {
            EventKind::Stats { stats } => self.stats = stats.clone(),
            // The full count comes when the turn is over, which can take minutes.
            // Until then, count the reply itself.
            EventKind::Model {
                turn, usage, cost, ..
            } => {
                let s = &mut self.stats;
                s.turns = s.turns.max(*turn);
                s.requests += 1;
                s.prompt_tokens += usage.prompt;
                s.cached_tokens += usage.cached;
                s.output_tokens += usage.output;
                s.reasoning_tokens += usage.reasoning;
                s.context_tokens = usage.prompt;
                match cost {
                    Some(cost) => {
                        s.cost += cost;
                        s.priced = true;
                    }
                    None => s.unpriced_usage = true,
                }
            }
            EventKind::Watch {
                name, cmd, state, ..
            } => {
                let watch = Watch {
                    name: listing::inline(name),
                    cmd: listing::inline(cmd),
                    state: *state,
                };
                match self.watches.iter_mut().find(|w| w.name == watch.name) {
                    Some(old) => *old = watch,
                    None => self.watches.push(watch),
                }
            }
            EventKind::Note { kind, text, .. } => {
                // `harness` is the general kind, `attach` says so itself; others name what spoke.
                let text = listing::inline(text);
                self.notes
                    .push(if matches!(kind.as_str(), "" | "harness" | "attach") {
                        text
                    } else {
                        format!("{}: {text}", listing::inline(kind))
                    });
            }
            _ => return false,
        }
        self.on
    }

    /// Scrolls the panel if the pointer is over it, and says whether it is.
    pub fn wheel(&mut self, column: usize, down: bool) -> bool {
        if self.left.is_none_or(|left| column < left) {
            return false;
        }
        self.top = if down {
            (self.top + 3).min(self.most)
        } else {
            self.top.saturating_sub(3)
        };
        true
    }

    /// The panel for `height` rows of the screen, right of a conversation of
    /// `main` columns.
    pub fn draw(
        &mut self,
        main: Option<usize>,
        height: usize,
        columns: usize,
        live: Option<Live>,
        p: &Paint,
    ) -> Option<Side> {
        self.left = main;
        let main = main?;
        // The first row is blank, level with the one above the header's box.
        let all = self.rows(inside(columns), live, p);
        let shown = self.window(&all, height.saturating_sub(1), p);
        let edge = theme::tint(p, theme::LINE, "│");
        let rows = (0..height)
            .map(|i| match i.checked_sub(1).and_then(|i| shown.get(i)) {
                Some(text) if !text.is_empty() => format!("{edge}  {text}"),
                _ => edge.clone(),
            })
            .collect();
        Some(Side {
            main,
            rows,
            color: p.on,
        })
    }

    /// The rows in view out of all there are.
    fn window(&mut self, all: &[String], room: usize, p: &Paint) -> Vec<String> {
        if all.len() <= room || room == 0 {
            (self.top, self.most) = (0, 0);
            return all.iter().take(room).cloned().collect();
        }
        // The last row says how much there is below it.
        let room = room - 1;
        self.most = all.len() - room;
        self.top = self.top.min(self.most);
        let below = self.most - self.top;
        let mut shown = all[self.top..self.top + room].to_vec();
        shown.push(if below > 0 {
            theme::tint(p, theme::DIM, &format!("↓ {below} more"))
        } else {
            theme::tint(p, theme::DIM, "↑ scroll up")
        });
        shown
    }

    fn rows(&self, room: usize, live: Option<Live>, p: &Paint) -> Vec<String> {
        let mut out = Page {
            rows: Vec::new(),
            room,
            p,
        };
        let title = if self.title.is_empty() {
            "New session"
        } else {
            &self.title
        };
        out.heading(title);
        let status = live.as_ref().map_or(self.status.as_str(), |l| l.status);
        out.line("Status", status, "");
        for (label, value) in &self.facts {
            out.line(label, value, "");
        }

        let s = &self.stats;
        let k = crate::k;
        let share = |part, whole: u64, word: &str| {
            if whole > 0 {
                format!("{} {word}", crate::pct(part, whole))
            } else {
                String::new()
            }
        };
        out.heading("Economy");
        out.line("Turns", &s.turns.to_string(), "");
        if s.goal_checks > 0 {
            out.line("Goal checks", &s.goal_checks.to_string(), "");
        }
        let skipped = if s.skipped > 0 {
            format!("{} skipped", s.skipped)
        } else {
            String::new()
        };
        out.line("Steps", &s.steps.to_string(), &skipped);
        out.toned(
            "Surprises",
            &s.surprises.to_string(),
            "",
            if s.surprises > 0 {
                theme::AMBER
            } else {
                theme::BODY
            },
        );
        let (held, made) = (u64::from(s.predictions_held), u64::from(s.predictions));
        if made > 0 {
            out.line("Predictions", &format!("{held} of {made} held"), "");
            out.bar(held, made, theme::SAGE, theme::AMBER);
        } else {
            out.line("Predictions", "none made", "");
        }
        out.line(
            "Prompt tokens",
            &k(s.prompt_tokens),
            &share(s.cached_tokens, s.prompt_tokens, "cached"),
        );
        out.bar(s.cached_tokens, s.prompt_tokens, theme::SAGE, theme::LINE);
        out.line(
            "Output tokens",
            &k(s.output_tokens),
            &share(s.reasoning_tokens, s.output_tokens, "thinking"),
        );
        out.bar(
            s.reasoning_tokens,
            s.output_tokens,
            theme::MUTED,
            theme::LINE,
        );
        if s.estimated_usage && !self.simulated {
            out.line("Usage", "partly estimated", "");
        }
        if self.simulated {
            out.toned("Cost", "none", "simulated", theme::AMBER);
        } else if s.priced {
            let about = if s.unpriced_usage {
                "for a part of it"
            } else {
                "at list price"
            };
            out.line("Cost", &format!("${:.4}", s.cost), about);
        } else if s.requests > 0 {
            out.toned("Cost", "no price known", "", theme::MUTED);
        } else {
            out.line("Cost", "$0", "");
        }
        out.line("Context", &format!("{} tokens", k(s.context_tokens)), "");
        let elapsed = live.map_or(s.elapsed_ms, |l| {
            s.elapsed_ms.max(self.before_ms + l.elapsed_ms)
        });
        let parts = if s.model_ms + s.tool_ms > 0 {
            format!(
                "model {} · tools {}",
                fmt_duration(s.model_ms),
                fmt_duration(s.tool_ms)
            )
        } else {
            String::new()
        };
        out.line("Time", &fmt_duration(elapsed), &parts);
        out.bar(
            s.model_ms,
            s.model_ms + s.tool_ms,
            theme::MUTED,
            theme::SAGE,
        );
        out.line("Kept out of context", &fmt_bytes(s.hidden_bytes), "");
        out.line("Repairs", &s.repairs.to_string(), "");
        out.line("Requests", &s.requests.to_string(), "");
        out.line("Retries", &s.retries.to_string(), "");
        out.line("Cache misses", &s.cache_misses.to_string(), "");

        out.heading("Checks");
        if self.watches.is_empty() {
            out.quiet("None yet");
        }
        for watch in &self.watches {
            let (tone, word) = match watch.state {
                WatchState::Pass => (theme::SAGE, "passing"),
                WatchState::Fail => (theme::AMBER, "failing"),
                WatchState::Unknown => (theme::MUTED, "not run"),
            };
            out.toned(&watch.name, word, "", tone);
            if watch.cmd != watch.name {
                out.quiet(&theme::fit(&watch.cmd, room));
            }
        }
        if !self.notes.is_empty() {
            out.heading("Notes");
        }
        for text in &self.notes {
            let mut rows = markdown::literal(text, room);
            if rows.len() > NOTE_ROWS {
                rows.truncate(NOTE_ROWS);
                if let Some(last) = rows.last_mut() {
                    *last = theme::fit(&format!("{last} …"), room);
                }
            }
            for row in rows {
                out.quiet(&row);
            }
        }
        out.rows
    }
}

/// Rows of a name at the left edge and its value at the right one.
struct Page<'a> {
    rows: Vec<String>,
    room: usize,
    p: &'a Paint,
}

impl Page<'_> {
    fn heading(&mut self, text: &str) {
        if !self.rows.is_empty() {
            self.rows.push(String::new());
        }
        let text = theme::fit(&listing::inline(text), self.room);
        self.rows.push(self.p.bold(&text));
    }

    fn quiet(&mut self, text: &str) {
        self.rows.push(theme::tint(self.p, theme::DIM, text));
    }

    fn line(&mut self, name: &str, value: &str, more: &str) {
        self.toned(name, value, more, theme::BODY);
    }

    /// `more` follows the value where both fit, and stands under it otherwise.
    fn toned(&mut self, name: &str, value: &str, more: &str, tone: Tone) {
        let p = self.p;
        // A long name gives way to its value, down to half the row.
        let name = theme::fit(name, self.room.saturating_sub(value.width() + 2).max(12));
        let free = self.room.saturating_sub(name.width() + 2);
        let value = theme::fit(value, free);
        let beside = !more.is_empty() && value.width() + 3 + more.width() <= free;
        let (end, cells) = if beside {
            let more = theme::tint(p, theme::DIM, &format!(" · {more}"));
            let cells = markdown::clean(&more).width();
            (more, cells)
        } else {
            (String::new(), 0)
        };
        let gap = self.room - name.width() - value.width() - cells;
        self.rows.push(format!(
            "{}{}{}{end}",
            theme::tint(p, theme::MUTED, &name),
            " ".repeat(gap),
            theme::tint(p, tone, &value)
        ));
        if !more.is_empty() && !beside {
            let more = theme::fit(more, self.room);
            let gap = " ".repeat(self.room - more.width());
            self.rows
                .push(format!("{gap}{}", theme::tint(p, theme::DIM, &more)));
        }
    }

    /// `part` of `whole` as a line in two tones.
    fn bar(&mut self, part: u64, whole: u64, tone: Tone, rest: Tone) {
        if whole == 0 || !self.p.on {
            return;
        }
        let room = self.room as u64;
        let part = part.min(whole);
        // Rounded, but a part that is there shows, and so does one that is missing.
        let mut full = (part * room + whole / 2) / whole;
        if part > 0 {
            full = full.max(1);
        }
        if part < whole {
            full = full.min(room - 1);
        }
        self.rows.push(format!(
            "{}{}",
            theme::tint(self.p, tone, &"━".repeat(full as usize)),
            theme::tint(self.p, rest, &"━".repeat((room - full) as usize))
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: Paint = Paint { on: true };

    fn event(kind: EventKind) -> Event {
        Event {
            seq: 1,
            ts: 1,
            kind,
        }
    }

    fn used() -> Panel {
        let mut panel = Panel {
            on: true,
            title: "Fix the login page".into(),
            status: "answered".into(),
            facts: vec![("Model", "a/very-long-model-name-that-goes-on:free".into())],
            ..Panel::default()
        };
        panel.hear(&event(EventKind::Stats {
            stats: Stats {
                turns: 2,
                requests: 3,
                prompt_tokens: 3_200,
                cached_tokens: 800,
                output_tokens: 53,
                reasoning_tokens: 42,
                elapsed_ms: 83_000,
                model_ms: 70_000,
                tool_ms: 13_000,
                cost: 0.0123,
                priced: true,
                ..Stats::default()
            },
        }));
        panel
    }

    fn plain(panel: &Panel, room: usize) -> Vec<String> {
        let rows = panel.rows(room, None, &P);
        rows.iter().map(|row| markdown::clean(row)).collect()
    }

    #[test]
    fn every_row_fits_and_values_end_in_one_column() {
        let panel = used();
        for room in [36, 40, 44] {
            let rows = plain(&panel, room);
            assert!(rows.iter().all(|row| row.width() <= room), "{rows:#?}");
            for name in ["Turns", "Prompt tokens", "Cost", "Context", "Model"] {
                let row = rows.iter().find(|row| row.starts_with(name)).unwrap();
                assert_eq!(row.width(), room, "{row:?}");
            }
            let text = rows.join("\n");
            for part in [
                "3.2k · 25% cached",
                "53 · 79% thinking",
                "$0.0123",
                "1m23s",
                "model 1m10s · tools 13s",
            ] {
                assert!(text.contains(part), "{part} is missing at {room}:\n{text}");
            }
        }
    }

    #[test]
    fn the_panel_stands_beside_the_conversation_and_keeps_its_rows() {
        let mut panel = used();
        let mut rows: Vec<String> = ["", "short", "\x1b[1m日本語\x1b[0m text", "x"]
            .map(String::from)
            .into();
        let main = 120 - cells(120, 40).unwrap();
        let side = panel.draw(Some(main), 3, 120, None, &P).unwrap();
        side.beside(&mut rows);
        let below = rows.pop().unwrap();
        assert_eq!(below, "x", "rows below the panel are left alone");
        for row in rows {
            let row = markdown::clean(&row);
            assert!(row.width() < 120, "{row:?}");
            let at = row.find('│').unwrap();
            assert_eq!(row[..at].width(), main, "{row:?}");
        }
        assert!(panel.draw(None, 3, 120, None, &P).is_none());
        assert!(!panel.wheel(200, true), "a hidden panel takes no wheel");
    }

    #[test]
    fn a_reply_counts_before_its_turn_is_over_and_only_once() {
        let mut panel = used();
        let reply = event(EventKind::Model {
            turn: 3,
            content: String::new(),
            reasoning: String::new(),
            calls: vec![],
            usage: sage_core::provider::Usage {
                prompt: 1_000,
                cached: 500,
                output: 100,
                ..Default::default()
            },
            cost: Some(0.01),
            finish: String::new(),
            ms: 1,
            repairs: 0,
            thought_ms: 0,
        });
        assert!(panel.hear(&reply));
        let s = &panel.stats;
        assert_eq!((s.turns, s.requests, s.prompt_tokens), (3, 4, 4_200));
        assert_eq!((s.context_tokens, s.output_tokens), (1_000, 153));
        assert!((s.cost - 0.0223).abs() < 1e-9);
        panel.hear(&event(EventKind::Stats {
            stats: Stats {
                turns: 3,
                prompt_tokens: 4_200,
                ..Stats::default()
            },
        }));
        assert_eq!(panel.stats.prompt_tokens, 4_200);
    }

    #[test]
    fn a_long_panel_scrolls_under_the_pointer_only() {
        let mut panel = used();
        let draw = |panel: &mut Panel| {
            let side = panel.draw(Some(80), 12, 120, None, &P).unwrap();
            markdown::clean(&side.rows.join("\n"))
        };
        let first = draw(&mut panel);
        assert!(first.contains("Fix the login page") && first.contains("more"));
        assert!(!panel.wheel(79, true));
        assert!(panel.wheel(80, true));
        assert!(!draw(&mut panel).contains("Fix the login page"));
        for _ in 0..40 {
            panel.wheel(80, true);
        }
        assert!(draw(&mut panel).contains("None yet"));
        for _ in 0..40 {
            panel.wheel(80, false);
        }
        assert_eq!(draw(&mut panel), first);
    }

    #[test]
    fn it_needs_a_wide_window_and_time_runs_on_during_a_run() {
        assert_eq!(cells(MIN_COLUMNS - 1, 40), None);
        assert_eq!(cells(200, MIN_ROWS - 1), None);
        for columns in MIN_COLUMNS..400 {
            let main = columns - cells(columns, 40).unwrap();
            assert_eq!(theme::margin(main), theme::margin(columns), "{columns}");
        }
        let mut panel = used();
        panel.set_stats(&panel.stats.clone());
        let live = Live {
            status: "working",
            elapsed_ms: 7_000,
        };
        let rows = panel.rows(38, Some(live), &P).join("\n");
        assert!(rows.contains("1m30s") && rows.contains("working"));
        panel.open(Some("b".into()), &[]);
        assert!(panel.on && panel.stats == Stats::default());
    }
}
