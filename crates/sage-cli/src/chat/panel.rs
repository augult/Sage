//! Open the activity above its answer on a temporary terminal screen. This keeps
//! scrollback, selections, and the suspended Reedline draft on the main screen.
//! Only the open disclosure captures the mouse, so normal selection still works.
use super::{ACCENT, Paint, activity, markdown};
use crossterm::{
    cursor::{Hide, MoveTo, Show},
    event::{
        self, DisableMouseCapture, EnableMouseCapture, Event as Input, KeyCode, KeyEventKind,
        KeyModifiers, MouseButton, MouseEventKind,
    },
    execute, queue,
    style::Print,
    terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen},
};
use sage_core::events::Event;
use std::io::{self, Write};

struct Screen;

impl Screen {
    fn enter() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        let guard = Screen;
        execute!(io::stderr(), EnterAlternateScreen, Hide, EnableMouseCapture)?;
        Ok(guard)
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        let _ = execute!(
            io::stderr(),
            DisableMouseCapture,
            LeaveAlternateScreen,
            Show
        );
        let _ = terminal::disable_raw_mode();
    }
}

struct Page {
    header: String,
    log: Vec<String>,
    answer: Vec<String>,
    height: usize,
    width: usize,
}

impl Page {
    fn new(events: &[Event], p: &Paint, verbose: bool) -> io::Result<Self> {
        let (w, h) = terminal::size()?;
        let width = (w as usize).saturating_sub(4);
        let height = h as usize;
        let header = activity::header(events, width, p, true);
        let log = activity::details(events, width.saturating_sub(2), p, verbose);
        let answer = activity::answer(events, width.min(112), p);
        Ok(Self {
            header,
            log,
            answer,
            height,
            width,
        })
    }

    fn capacities(&self) -> (usize, usize) {
        // Leave the heading, separator and key guide fixed. Scroll the log first,
        // then the answer if both are longer than their part of the screen.
        let space = self.height.saturating_sub(3);
        let preview = self.answer.len().min(space / 3);
        let log = self.log.len().min(space - preview);
        (log, space - log)
    }

    fn draw(
        &self,
        p: &Paint,
        index: usize,
        total: usize,
        verbose: bool,
        offset: &mut usize,
    ) -> io::Result<usize> {
        let mut out = io::stderr().lock();
        queue!(out, MoveTo(0, 0), Clear(ClearType::All))?;
        if self.width < 18 || self.height < 6 {
            queue!(
                out,
                Print(markdown::clip("Resize · Esc closes", self.width))
            )?;
            out.flush()?;
            return Ok(1);
        }
        let (log_rows, answer_rows) = self.capacities();
        let log_max = self.log.len() - log_rows;
        let max = log_max + self.answer.len().saturating_sub(answer_rows);
        *offset = (*offset).min(max);
        let log_start = (*offset).min(log_max);
        let answer_start = offset.saturating_sub(log_max);
        let accent = |s: &str| p.wrap(&format!("38;5;{ACCENT}"), s);
        queue!(out, MoveTo(2, 0), Print(&self.header))?;
        for (i, line) in self.log.iter().skip(log_start).take(log_rows).enumerate() {
            queue!(
                out,
                MoveTo(2, i as u16 + 1),
                Print(accent("│ ")),
                Print(line)
            )?;
        }
        let position = if log_rows < self.log.len() {
            format!(
                "└─ {}–{} of {} ",
                log_start + 1,
                log_start + log_rows,
                self.log.len()
            )
        } else {
            "└".into()
        };
        let rule = format!(
            "{position}{}",
            "─".repeat(self.width.saturating_sub(position.chars().count()).min(76))
        );
        queue!(
            out,
            MoveTo(2, log_rows as u16 + 1),
            Print(p.dim(markdown::clip(&rule, self.width)))
        )?;
        for (i, line) in self
            .answer
            .iter()
            .skip(answer_start)
            .take(answer_rows)
            .enumerate()
        {
            queue!(out, MoveTo(2, (i + log_rows + 2) as u16), Print(line))?;
        }
        let reply = if total > 1 {
            format!("← → Reply {}/{total}   ", index + 1)
        } else {
            String::new()
        };
        let verbosity = if verbose { "compact" } else { "full log" };
        let scroll = if max > 0 { "↑ ↓ Scroll   " } else { "" };
        let keys = format!("{scroll}{reply}V {verbosity}   Ctrl+O / Esc collapse");
        queue!(
            out,
            MoveTo(2, self.height as u16 - 1),
            Print(accent(markdown::clip(&keys, self.width)))
        )?;
        out.flush()?;
        Ok(log_rows.max(1))
    }
}

pub(super) fn show(
    replies: &[&[Event]],
    mut index: usize,
    p: &Paint,
    mut verbose: bool,
) -> io::Result<()> {
    let _guard = Screen::enter()?;
    let mut offset = 0usize;
    let mut page = Page::new(replies[index], p, verbose)?;
    let mut redraw = true;
    let mut step = 1;
    loop {
        if redraw {
            step = page.draw(p, index, replies.len(), verbose, &mut offset)?;
        }
        redraw = true;
        match event::read()? {
            Input::Key(k) if k.kind != KeyEventKind::Release => match k.code {
                KeyCode::Esc | KeyCode::F(2) | KeyCode::Char('q') => break,
                KeyCode::Char('o' | 'c') if k.modifiers.contains(KeyModifiers::CONTROL) => break,
                KeyCode::Up | KeyCode::Char('k') => offset = offset.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => offset = offset.saturating_add(1),
                KeyCode::PageUp => offset = offset.saturating_sub(step),
                KeyCode::PageDown | KeyCode::Char(' ') => offset = offset.saturating_add(step),
                KeyCode::Home => offset = 0,
                KeyCode::End => offset = usize::MAX,
                KeyCode::Left | KeyCode::Right | KeyCode::Char('v' | 'V') => {
                    match k.code {
                        KeyCode::Left => index = index.saturating_sub(1),
                        KeyCode::Right => index = (index + 1).min(replies.len() - 1),
                        _ => verbose = !verbose,
                    }
                    page = Page::new(replies[index], p, verbose)?;
                    offset = 0;
                }
                _ => redraw = false,
            },
            Input::Resize(..) => page = Page::new(replies[index], p, verbose)?,
            Input::Mouse(mouse) => match mouse.kind {
                MouseEventKind::ScrollUp => offset = offset.saturating_sub(3),
                MouseEventKind::ScrollDown => offset = offset.saturating_add(3),
                MouseEventKind::Down(MouseButton::Left) if mouse.row == 0 => break,
                _ => redraw = false,
            },
            _ => redraw = false,
        }
    }
    Ok(())
}
