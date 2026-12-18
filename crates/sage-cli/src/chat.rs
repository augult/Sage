//! `sage` in a terminal: a conversation with `/` commands.
//!
//! A line editor reads a message or a command. A message goes to the current session, or opens
//! one, and its run is followed here until it ends: Ctrl-C stops it, an approval is one key, and
//! a question the model asks is answered with the next message (a number picks a choice).

mod activity;
mod markdown;
#[cfg(windows)]
mod windows_clipboard;

use super::{Paint, Printer, parse_run};
use crossterm::clipboard::CopyToClipboard;
use crossterm::event::{self as term, Event as TermEvent, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::{execute, terminal};
use nu_ansi_term::{Color, Style};
use reedline::{
    Completer, CompletionResult, EditCommand, EditMode, Emacs, ExampleHighlighter,
    FileBackedHistory, Highlighter, IdeMenu, InputMode, MenuBuilder, Prompt, PromptEditMode,
    PromptHistorySearch, PromptHistorySearchStatus, Reedline, ReedlineEvent, ReedlineMenu,
    ReedlineRawEvent, RepaintSignal, Signal, Span, StatusLine, StyledText, Suggestion,
    ValidationResult, Validator, default_emacs_keybindings,
};
use sage_core::events::{Channel, Event, EventKind, FinishStatus, GoalState};
use sage_core::harness::{Changes, Harness, SessionMeta, SessionStatus, StartRequest};
use sage_core::util::one_line;
use std::borrow::Cow;
use std::collections::VecDeque;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use unicode_width::UnicodeWidthStr;

/// Sage green, from the 256-colour palette.
const ACCENT: u8 = 108;
const MENU: &str = "complete";
const MENU_ROWS: u16 = 5;

fn menu_padding(rows: usize) -> usize {
    // At small heights, four blank picker rows consume a large part of the chat.
    rows.saturating_sub(19).min(usize::from(MENU_ROWS - 1))
}

struct Command {
    name: &'static str,
    args: &'static str,
    about: &'static str,
}

const COMMANDS: &[Command] = &[
    Command {
        name: "help",
        args: "",
        about: "commands and keys",
    },
    Command {
        name: "new",
        args: "",
        about: "start a new session",
    },
    Command {
        name: "clear",
        args: "",
        about: "clear the screen and start a new session",
    },
    Command {
        name: "sessions",
        args: "",
        about: "list recent sessions",
    },
    Command {
        name: "resume",
        args: "<id>",
        about: "continue a stored session",
    },
    Command {
        name: "rename",
        args: "<title>",
        about: "rename this session",
    },
    Command {
        name: "connect",
        args: "<provider|url>",
        about: "add an API key, or an endpoint of your own",
    },
    Command {
        name: "provider",
        args: "[id]",
        about: "show or switch the provider",
    },
    Command {
        name: "model",
        args: "[name]",
        about: "show or switch the model",
    },
    Command {
        name: "effort",
        args: "[auto|low|high|max]",
        about: "how hard the model thinks",
    },
    Command {
        name: "permissions",
        args: "[auto|ask]",
        about: "act freely, or ask before every change",
    },
    Command {
        name: "skills",
        args: "[name]",
        about: "list skills, or switch one on",
    },
    Command {
        name: "goal",
        args: "[condition|clear]",
        about: "keep working until a check agrees",
    },
    Command {
        name: "init",
        args: "",
        about: "write an AGENTS.md for this project",
    },
    Command {
        name: "cd",
        args: "<dir>",
        about: "folder for new sessions",
    },
    Command {
        name: "diff",
        args: "",
        about: "what changed in the folder (git)",
    },
    Command {
        name: "status",
        args: "",
        about: "provider, model, folder and session",
    },
    Command {
        name: "cost",
        args: "",
        about: "tokens, cost and time of this session",
    },
    Command {
        name: "reply",
        args: "[reply]",
        about: "reread the latest or a numbered answer",
    },
    Command {
        name: "copy",
        args: "[reply]",
        about: "copy the latest or a numbered question as plain text",
    },
    Command {
        name: "progress",
        args: "[on|off]",
        about: "toggle midway messages while Sage works",
    },
    Command {
        name: "verbose",
        args: "",
        about: "show reasoning and every observation",
    },
    Command {
        name: "exit",
        args: "",
        about: "quit (also Ctrl-D)",
    },
];

const INIT: &str = "Write an AGENTS.md at the root of this project for coding agents that will work on it: \
what the project is, how to build, test and lint it, and the conventions worth knowing. Keep it short \
and accurate: confirm each command in the code and configuration, and run the cheap ones. If an \
AGENTS.md is already there, improve it instead.";

/// What the prompt, the footer and the completions show. Rebuilt before each line is read.
#[derive(Default)]
struct View {
    cwd: PathBuf,
    /// The line as the completer last saw it: what Enter decides by while a menu is open.
    typed: String,
    sending: bool,
    live_reply: Option<LiveReply>,
    footer: Vec<String>,
    reanchoring: bool,
    providers: Vec<(String, String)>,
    models: Vec<String>,
    disk_menu: Option<DiskMenu>,
}

type Candidates = Vec<(String, String)>;

/// Filesystem-backed suggestions belong to the open menu, not every chat prompt.
struct DiskMenu {
    h: Harness,
    rows: Option<(String, Candidates)>,
}

impl DiskMenu {
    fn candidates(&mut self, name: &str, cwd: &Path) -> &Candidates {
        if self.rows.as_ref().is_none_or(|(key, _)| *key != name) {
            let rows = if name == "skills" {
                self.h
                    .skills(Some(&cwd.to_string_lossy()))
                    .into_iter()
                    .map(|s| (s.name, s.description))
                    .collect()
            } else {
                self.h
                    .list()
                    .into_iter()
                    .filter(|m| m.why_closed.is_none())
                    .take(20)
                    .map(|m| (m.id, one_line(&m.title, 50)))
                    .collect()
            };
            self.rows = Some((name.to_owned(), rows));
        }
        &self.rows.as_ref().expect("set above").1
    }
}

type Shared = Arc<Mutex<View>>;

enum Flow {
    Go,
    Quit,
}

enum Answer {
    Yes,
    No,
    Stop,
}

/// `~` for the home directory, as people write paths.
fn tilde(path: &Path) -> String {
    let home = sage_core::util::home_dir();
    match path.strip_prefix(&home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) => format!("~{}{}", std::path::MAIN_SEPARATOR, rest.display()),
        Err(_) => path.display().to_string(),
    }
}

fn width() -> usize {
    terminal::size().map_or(80, |(w, _)| w as usize).max(20)
}

/// A one-cell inset on each side, as in the Sage information banner.
fn rounded_box(rows: Vec<(String, String)>, inner: usize, paint: &Paint) -> Vec<String> {
    let edge = |s: &str| paint.wrap(&format!("38;5;{ACCENT}"), s);
    let border = "─".repeat(inner + 2);
    let mut result = Vec::with_capacity(rows.len() + 2);
    result.push(edge(&format!("╭{border}╮")));
    for (plain, painted) in rows {
        // A clipped row is rendered unstyled: never cut an ANSI escape or
        // a multi-codepoint grapheme to align the right edge.
        let (painted, visible) = if plain.width() > inner {
            let cut = if inner == 0 {
                String::new()
            } else {
                format!("{}…", markdown::clip(&plain, inner - 1))
            };
            let visible = cut.width();
            (cut, visible)
        } else {
            (painted, plain.width())
        };
        result.push(format!(
            "{} {painted}{} {}",
            edge("│"),
            " ".repeat(inner.saturating_sub(visible)),
            edge("│")
        ));
    }
    result.push(edge(&format!("╰{border}╯")));
    result
}

/// `~/x`, relative or absolute: a path as typed, against `cwd`.
fn expand(cwd: &Path, typed: &str) -> PathBuf {
    if typed == "~" {
        sage_core::util::home_dir()
    } else if let Some(rest) = typed.strip_prefix("~/") {
        sage_core::util::home_dir().join(rest)
    } else {
        cwd.join(typed)
    }
}

const ATTACHMENT_PUNCTUATION: [char; 7] = [',', '.', ';', ':', ')', '?', '!'];

struct AttachmentToken<'a> {
    start: usize,
    end: usize,
    path: Cow<'a, str>,
    quoted: bool,
    closed: bool,
}

/// Parse both `@file` and `@"file with spaces"`. Completion uses the same
/// tokens, including an unfinished quote, so its suggestions round-trip.
fn attachment_tokens(text: &str) -> impl Iterator<Item = AttachmentToken<'_>> {
    let mut remaining = text;
    std::iter::from_fn(move || {
        loop {
            let from = remaining.trim_start();
            if from.is_empty() {
                return None;
            }
            let start = text.len() - from.len();
            if let Some(quoted) = from.strip_prefix("@\"") {
                let mut path = String::new();
                let mut next = quoted.char_indices().peekable();
                let mut end = None;
                while let Some((at, ch)) = next.next() {
                    match ch {
                        '"' => {
                            end = Some(at + 3);
                            break;
                        }
                        '\\' if next.peek().is_some_and(|(_, ch)| matches!(ch, '\\' | '"')) => {
                            if let Some((_, escaped)) = next.next() {
                                path.push(escaped);
                            }
                        }
                        _ => path.push(ch),
                    }
                }
                let length = end.unwrap_or(from.len());
                remaining = &from[length..];
                // A closing quote must end the word (ordinary punctuation may follow).
                if end.is_some()
                    && remaining.chars().next().is_some_and(|ch| {
                        !ch.is_whitespace() && !ATTACHMENT_PUNCTUATION.contains(&ch)
                    })
                {
                    remaining = remaining
                        .find(char::is_whitespace)
                        .map_or("", |at| &remaining[at..]);
                    continue;
                }
                return Some(AttachmentToken {
                    start,
                    end: start + length,
                    path: Cow::Owned(path),
                    quoted: true,
                    closed: end.is_some(),
                });
            }
            let length = from.find(char::is_whitespace).unwrap_or(from.len());
            remaining = &from[length..];
            if let Some(path) = from[..length].strip_prefix('@') {
                return Some(AttachmentToken {
                    start,
                    end: start + length,
                    path: Cow::Borrowed(path),
                    quoted: false,
                    closed: true,
                });
            }
        }
    })
}

/// What attachment tokens in a message name that are files.
fn attachments(text: &str, cwd: &Path) -> Vec<String> {
    attachment_tokens(text)
        .filter(|token| token.closed)
        .map(|token| {
            let path = if token.quoted {
                &token.path
            } else {
                token.path.trim_end_matches(ATTACHMENT_PUNCTUATION)
            };
            expand(cwd, path)
        })
        .filter(|path| path.is_file())
        .map(|path| path.to_string_lossy().into_owned())
        .collect()
}

/// A finished run's state, in a word or two.
fn state_word(m: &SessionMeta) -> &'static str {
    match (m.status, m.outcome, m.verified) {
        (SessionStatus::Running, _, _) => "running",
        (_, Some(FinishStatus::Done), Some(true)) => "done ✓",
        (_, Some(FinishStatus::Done), _) => "done",
        (_, Some(FinishStatus::Yielded), _) => "waiting",
        (_, Some(FinishStatus::Stopped), _) => "stopped",
        (_, Some(FinishStatus::Budget), _) => "out of budget",
        (_, Some(FinishStatus::Incomplete), _) => "incomplete",
        (_, Some(FinishStatus::Error), _) => "failed",
        _ => "–",
    }
}

fn suggestion(
    value: String,
    description: String,
    span: Span,
    append_whitespace: bool,
) -> Suggestion {
    Suggestion {
        value,
        description: (!description.is_empty()).then_some(description),
        span,
        append_whitespace,
        ..Default::default()
    }
}

/// Completions for `/commands`, their arguments and `@files`.
struct Complete {
    view: Shared,
}

impl Complete {
    fn paths(
        &self,
        typed: &str,
        start: usize,
        end: usize,
        prefix: &str,
        dirs_only: bool,
        quoted: bool,
    ) -> Vec<Suggestion> {
        let cwd = self.view.lock().unwrap().cwd.clone();
        let (dir, stem) = match typed.rfind('/') {
            Some(at) => (&typed[..=at], &typed[at + 1..]),
            None => ("", typed),
        };
        let Ok(entries) = std::fs::read_dir(expand(&cwd, if dir.is_empty() { "." } else { dir }))
        else {
            return Vec::new();
        };
        let mut found: Vec<(bool, String)> = entries
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().into_string().ok()?;
                if !name.starts_with(stem) || (!stem.starts_with('.') && name.starts_with('.')) {
                    return None;
                }
                let is_dir = e.file_type().ok()?.is_dir();
                (is_dir || !dirs_only).then_some((is_dir, name))
            })
            .collect();
        found.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        found
            .into_iter()
            .take(40)
            .map(|(is_dir, name)| {
                let slash = if is_dir { "/" } else { "" };
                let path = format!("{dir}{name}{slash}");
                let value = if prefix == "@"
                    && (quoted
                        || path.contains(char::is_whitespace)
                        || path.contains('"')
                        || path.ends_with(ATTACHMENT_PUNCTUATION))
                {
                    let escaped = path.replace('\\', "\\\\").replace('"', "\\\"");
                    let close = if is_dir { "" } else { "\"" };
                    format!("@\"{escaped}{close}")
                } else {
                    format!("{prefix}{path}")
                };
                suggestion(value, String::new(), Span::new(start, end), !is_dir)
            })
            .collect()
    }
}

// Finishing a token while editing its middle replaces the token, not just
// the typed prefix. Keep any arguments that follow the token.
fn completion_token_end(line: &str, position: usize) -> usize {
    line[position..]
        .find(char::is_whitespace)
        .map_or(line.len(), |offset| position + offset)
}

impl Completer for Complete {
    fn complete(&mut self, line: &str, pos: usize) -> CompletionResult {
        let pos = line.floor_char_boundary(pos.min(line.len()));
        let before = &line[..pos];
        {
            let mut view = self.view.lock().unwrap();
            line.clone_into(&mut view.typed);
            if !before.starts_with("/resume ")
                && !before.starts_with("/skills ")
                && let Some(menu) = &mut view.disk_menu
            {
                menu.rows = None;
            }
        }
        if let Some(token) = attachment_tokens(before).last()
            && token.end == pos
            && (!token.quoted || !token.closed)
        {
            return CompletionResult::fresh(self.paths(
                &token.path,
                token.start,
                pos,
                "@",
                false,
                token.quoted,
            ));
        }
        let Some(rest) = before.strip_prefix('/') else {
            return CompletionResult::fresh(Vec::<Suggestion>::new());
        };
        if line.contains('\n') {
            return CompletionResult::fresh(Vec::<Suggestion>::new());
        }
        let Some(space) = rest.find(' ') else {
            let end = completion_token_end(line, pos);
            let found: Vec<Suggestion> = COMMANDS
                .iter()
                .filter(|c| c.name.starts_with(rest))
                .map(|c| {
                    let shown = if c.args.is_empty() {
                        c.about.to_string()
                    } else {
                        format!("{}  {}", c.args, c.about)
                    };
                    suggestion(
                        format!("/{}", c.name),
                        shown,
                        Span::new(0, end),
                        !c.args.is_empty() && end == line.len(),
                    )
                })
                .collect();
            return CompletionResult::fresh(found);
        };
        let command = &rest[..space];
        let arg = rest[space + 1..].trim_start();
        let start = pos - arg.len();
        if command == "cd" {
            return CompletionResult::fresh(self.paths(arg, start, pos, "", true, false));
        }
        let mut view = self.view.lock().unwrap();
        let fixed = |values: &[(&str, &str)]| -> Vec<(String, String)> {
            values
                .iter()
                .map(|(v, d)| (v.to_string(), d.to_string()))
                .collect()
        };
        let candidates: Vec<(String, String)> = match command {
            "provider" | "connect" => view.providers.clone(),
            "model" => view
                .models
                .iter()
                .map(|m| (m.clone(), String::new()))
                .collect(),
            "skills" | "resume" => {
                let View { cwd, disk_menu, .. } = &mut *view;
                disk_menu
                    .as_mut()
                    .map_or_else(Vec::new, |menu| menu.candidates(command, cwd).clone())
            }
            "effort" => fixed(&[
                (
                    "auto",
                    "recommended: starts low, rises by itself when the task needs it",
                ),
                ("low", "fast and cheap"),
                ("high", "thinks more"),
                ("max", "thinks most"),
            ]),
            "mode" => fixed(&[
                ("sage", "predictions, scripts and watches (default)"),
                ("default", "the conventional loop of other harnesses"),
            ]),
            "permissions" => fixed(&[
                ("auto", "edit and run commands without asking"),
                ("ask", "ask before every edit and command"),
            ]),
            "progress" => fixed(&[
                ("on", "show midway messages"),
                ("off", "keep them in activity only"),
            ]),
            "goal" => fixed(&[("clear", "drop the goal")]),
            _ => Vec::new(),
        };
        let end = completion_token_end(line, pos);
        let found: Vec<Suggestion> = candidates
            .into_iter()
            .filter(|(value, _)| value.starts_with(arg))
            .map(|(value, about)| suggestion(value, about, Span::new(start, end), false))
            .collect();
        CompletionResult::fresh(found)
    }
}

const SENT_GRAY_INDEX: u8 = 236;
const SENT_GRAY: Color = Color::Fixed(SENT_GRAY_INDEX);

fn sent_marker(marker: &str) -> String {
    Style::new()
        .on(SENT_GRAY)
        .fg(Color::Fixed(ACCENT))
        .bold()
        .paint(marker)
        .to_string()
}

fn sent_style() -> Style {
    Style::new().fg(Color::Fixed(255)).on(SENT_GRAY)
}

// Fill to the terminal edge without printing into the last cell, which
// would wrap on terminals with automatic margins.
const GRAY_ROW: &str = "\x1b[48;5;236m\x1b[2K\x1b[0m";

fn sent_rows(text: &str, columns: usize) -> Vec<String> {
    let mut rendered = vec![GRAY_ROW.to_owned()];
    for (i, row) in markdown::literal(text, columns.saturating_sub(6).max(1))
        .iter()
        .enumerate()
    {
        let marker = if columns >= 8 {
            if i == 0 { " ›  " } else { "    " }
        } else {
            ""
        };
        rendered.push(format!(
            "{GRAY_ROW}{}{}",
            sent_marker(marker),
            sent_style().paint(row)
        ));
    }
    rendered.push(GRAY_ROW.to_owned());
    rendered
}

struct SentMessage {
    text: String,
    size: (u16, u16),
    rows: usize,
}

impl SentMessage {
    fn can_repaint(&self, size: (u16, u16)) -> bool {
        self.size == size && self.rows + 1 < usize::from(size.1)
    }
}

fn sent_message(text: &str, rewind_blank: bool) -> SentMessage {
    let size = terminal::size().unwrap_or((80, 24));
    let rendered = sent_rows(text, usize::from(size.0).max(1));
    if rewind_blank {
        eprint!("\x1b[1A\r");
    }
    eprint!("\x1b[?2026h");
    for row in &rendered {
        eprintln!("{row}");
    }
    eprint!("\x1b[?2026l");
    SentMessage {
        text: text.to_owned(),
        size,
        rows: rendered.len(),
    }
}

struct ActivityData {
    events: Vec<Event>,
    reply: usize,
    total: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReplyPlacement {
    InPlace,
    Committed,
}

struct LiveReply {
    events: Vec<Event>,
    question: Option<String>,
    open: bool,
    page: usize,
    placement: ReplyPlacement,
    verbose: bool,
    color: bool,
    cache: Option<(usize, usize, bool, usize, String)>,
    detail_cache: activity::DetailCache,
    answer_cache: activity::AnswerCache,
}

impl LiveReply {
    fn detail_room(
        columns: usize,
        rows: usize,
        body_rows: usize,
        question_rows: usize,
    ) -> Option<usize> {
        // Budget for the question, heading, spacing, box edges, editor and
        // footer. Use fewer detail rows on short screens, not a detached copy.
        let remaining = rows
            .checked_sub(menu_padding(rows) + 12 + body_rows + question_rows.saturating_sub(3))?;
        (columns >= 24 && remaining >= 2).then_some(remaining.min(12))
    }

    fn viewport_rows(lines: impl Iterator<Item = impl AsRef<str>>, columns: usize) -> usize {
        lines
            .map(|line| {
                markdown::clean(line.as_ref())
                    .width()
                    .max(1)
                    .div_ceil(columns.max(1))
            })
            .sum()
    }

    fn resize_anchor(&mut self, columns: usize, rows: usize) -> Option<String> {
        let (old_columns, old_rows, _, _, painted) = self.cache.as_ref()?;
        if (*old_columns, *old_rows) == (columns, rows) {
            return None;
        }
        // Reedline derives its new anchor from the cursor and the prompt
        // height. The terminal still has the OLD prompt, reflowed at the
        // NEW width. First re-anchor using that footprint; then paint the
        // new layout. Don't print any of the old text again.
        let before = Self::viewport_rows(painted.lines(), columns);
        self.cache = None;
        Some("\r\n".repeat(before.min(rows.saturating_sub(2))))
    }

    fn close(&mut self) {
        self.open = false;
        self.page = 0;
    }

    fn commit(&mut self) {
        if self.placement == ReplyPlacement::InPlace {
            self.placement = ReplyPlacement::Committed;
        }
        self.close();
        self.question = None;
        self.cache = None;
        self.answer_cache = activity::AnswerCache::default();
    }

    fn prompt(&mut self, columns: usize, rows: usize) -> String {
        if let Some((w, h, open, page, painted)) = &self.cache
            && (*w, *h, *open, *page) == (columns, rows, self.open, self.page)
        {
            return painted.clone();
        }
        let paint = Paint { on: self.color };
        let (block, separator) = if self.placement == ReplyPlacement::InPlace {
            let body = self.answer_cache.rows(&self.events, columns, &paint);
            let question = self
                .question
                .as_deref()
                .map(|question| sent_rows(question, columns));
            let room = Self::detail_room(
                columns,
                rows,
                body.len(),
                question.as_ref().map_or(0, Vec::len),
            );
            let detail_rows = if let Some(question) = &question {
                // A shrink happens in the emulator before Sage receives it.
                // Keep the editable turn shallow even after horizontal reflow
                // to a 48×16 pane; otherwise its first rows become immutable
                // scrollback before we can rewrap the question.
                rows.min(16).saturating_sub(
                    8 + Self::viewport_rows(question.iter(), 48)
                        + Self::viewport_rows(body.iter(), 46),
                )
            } else {
                room.unwrap_or(1)
            };
            let block = activity::reply_block(
                &self.events,
                columns,
                &paint,
                body,
                true,
                self.open.then_some(activity::PageView {
                    room: detail_rows,
                    index: &mut self.page,
                    cache: &mut self.detail_cache,
                    verbose: self.verbose,
                }),
                question.is_some(),
            );
            if let Some(question) = question {
                (format!("{}\n{block}", question.join("\n")), "\r\n")
            } else {
                (block, if room.is_some() { "\r\n\r\n" } else { "\r\n" })
            }
        } else if self.open {
            let room = rows.saturating_sub(menu_padding(rows) + 11).min(12);
            (
                activity::preview(
                    &self.events,
                    columns,
                    &paint,
                    activity::PageView {
                        room,
                        index: &mut self.page,
                        cache: &mut self.detail_cache,
                        verbose: self.verbose,
                    },
                ),
                "\r\n",
            )
        } else {
            (String::new(), "")
        };
        let painted = if block.is_empty() {
            block
        } else {
            block.replace('\n', "\r\n") + separator
        };
        self.cache = Some((columns, rows, self.open, self.page, painted.clone()));
        painted
    }

    fn static_block(&mut self) -> String {
        let columns = width();
        let paint = Paint { on: self.color };
        let body = self.answer_cache.rows(&self.events, columns, &paint);
        activity::reply_block(&self.events, columns, &paint, body, false, None, false)
    }
}

struct Line(Shared, RepaintSignal);

impl Prompt for Line {
    fn render_prompt_left(&self) -> Cow<'_, str> {
        let mut view = self.0.lock().unwrap();
        let (w, h) = terminal::size().unwrap_or((80, 24));
        view.reanchoring = false;
        if let Some(reply) = &mut view.live_reply {
            let (w, h) = (w as usize, h as usize);
            if let Some(anchor) = reply.resize_anchor(w, h) {
                view.reanchoring = true;
                self.1.request_repaint();
                return Cow::Owned(anchor);
            }
            return Cow::Owned(reply.prompt(w, h));
        }
        Cow::Borrowed("")
    }
    fn render_prompt_right(&self) -> Cow<'_, str> {
        Cow::Borrowed("")
    }
    fn render_prompt_indicator(&self, _mode: PromptEditMode) -> Cow<'_, str> {
        if self.0.lock().unwrap().sending {
            Cow::Borrowed("")
        } else {
            Cow::Borrowed("› ")
        }
    }
    fn render_prompt_multiline_indicator(&self) -> Cow<'_, str> {
        if self.0.lock().unwrap().sending {
            Cow::Owned(sent_marker("    "))
        } else {
            Cow::Borrowed("  ")
        }
    }
    fn render_prompt_history_search_indicator(&self, search: PromptHistorySearch) -> Cow<'_, str> {
        let failing = match search.status {
            PromptHistorySearchStatus::Passing => "",
            PromptHistorySearchStatus::Failing => "no match: ",
        };
        Cow::Owned(format!("({failing}search {}) ", search.term))
    }
    fn get_indicator_color(&self) -> Color {
        Color::Fixed(ACCENT)
    }
}

/// Under the line being typed: a rule, and where the next message goes.
struct Footer {
    view: Shared,
    color: bool,
}

impl StatusLine for Footer {
    fn status(&mut self, line: &str, _pos: usize, columns: u16, _ansi: bool) -> String {
        let columns = usize::from(columns);
        if columns < 8 {
            return String::new();
        }
        // The picker replaces the usual footer. Reserve its footprint before
        // opening it so the conversation stays anchored even at the bottom.
        if line.starts_with('/') && !line.starts_with("//") {
            if let Some((name, _)) = line[1..].split_once(' ')
                && let Some(cmd) = COMMANDS
                    .iter()
                    .find(|c| c.name == name && !c.args.is_empty())
            {
                let hint = format!("  {}  {}", cmd.args, cmd.about);
                return Paint { on: self.color }.dim(markdown::clip(&hint, columns - 1));
            }
            let hint = markdown::clip("  ↑ ↓ browse    Enter select    Esc dismiss", columns - 1);
            return Paint { on: self.color }.dim(hint);
        }
        let rule = "─".repeat(columns - 1);
        let available = columns - 4;
        let view = self.view.lock().unwrap();
        if view.reanchoring {
            return String::new();
        }
        let info = footer_text(&view.footer, &view.cwd, available);
        let rows = terminal::size().map_or(24, |(_, h)| usize::from(h));
        // The expanded details can use the rows normally reserved for
        // completions. Don't scroll the question away to preserve empty rows.
        let open = view.live_reply.as_ref().is_some_and(|reply| reply.open);
        let padding = "\n ".repeat(if open { 0 } else { menu_padding(rows) });
        format!(
            "{}{padding}",
            Paint { on: self.color }.dim(&format!("{rule}\n  {info}"))
        )
    }
}

fn footer_text(parts: &[String], cwd: &Path, available: usize) -> String {
    let fit = |text: &str| text.width() <= available;
    let full = one_line(&parts.join(" · "), available);
    if fit(&full) {
        return full;
    }
    // A long model name must not hide whether Sage asks before acting. Show
    // complete fields, preferring permissions to the model, folder and session.
    let folder = tilde(cwd);
    let mut compact = Vec::new();
    if let Some(mode) = parts.iter().find_map(|s| s.strip_prefix("permissions ")) {
        let long = format!("permissions {mode}");
        let mode = if fit(&long) { long } else { mode.to_owned() };
        compact.push(mode);
    }
    for part in parts {
        if part.starts_with("permissions ") {
            continue;
        }
        let part = if part == &folder {
            cwd.file_name()
                .map(|name| format!("…{}{}", std::path::MAIN_SEPARATOR, name.to_string_lossy()))
                .unwrap_or_else(|| part.clone())
        } else {
            one_line(part, available)
        };
        let used = compact.iter().map(|s| s.width()).sum::<usize>() + 3 * compact.len();
        if used + part.width() <= available {
            compact.push(part);
        }
    }
    markdown::clip(&compact.join(" · "), available).to_owned()
}

/// What Enter does, by the line the completer last saw. On a command it runs the entry the menu
/// has picked (`/sta` runs `/status`), or the line as typed where the argument is still empty
/// (`/connect ` lists providers rather than picking the first). On `@file` it only takes the
/// file, and the message goes on.
fn enter_for(line: &str) -> ReedlineEvent {
    if line.contains('\n') {
        return ReedlineEvent::Multiple(vec![ReedlineEvent::Esc, ReedlineEvent::Submit]);
    }
    if !line.starts_with('/')
        || attachment_tokens(line)
            .last()
            .is_some_and(|token| token.end == line.len() && (!token.quoted || !token.closed))
    {
        return ReedlineEvent::Enter;
    }
    match line.split_once(' ') {
        Some((_, arg)) if arg.trim().is_empty() => {
            ReedlineEvent::Multiple(vec![ReedlineEvent::Esc, ReedlineEvent::Submit])
        }
        _ => ReedlineEvent::Multiple(vec![ReedlineEvent::Enter, ReedlineEvent::Submit]),
    }
}

fn paste_into_draft(text: &str) -> ReedlineEvent {
    let content = text.replace("\r\n", "\n").replace('\r', "\n");
    let content: String = content
        .chars()
        .filter(|&ch| !ch.is_control() || matches!(ch, '\n' | '\t'))
        .collect();
    if content.is_empty() {
        // Empty clipboard/image-only paste must not erase a selection.
        ReedlineEvent::None
    } else {
        ReedlineEvent::Multiple(vec![
            ReedlineEvent::Edit(vec![EditCommand::InsertString(content)]),
            ReedlineEvent::Esc,
        ])
    }
}

/// Emacs keys, with Enter as `enter_for` says.
struct Keys {
    inner: Emacs,
    view: Shared,
}

impl EditMode for Keys {
    fn parse_event(&mut self, event: ReedlineRawEvent) -> ReedlineEvent {
        let event: TermEvent = event.into();
        if let TermEvent::Paste(text) = &event {
            return paste_into_draft(text);
        }
        #[cfg(windows)]
        if let TermEvent::Key(key) = &event
            && key.kind == KeyEventKind::Press
            && matches!(
                (key.code, key.modifiers),
                (
                    KeyCode::Char('v'),
                    KeyModifiers::ALT | KeyModifiers::CONTROL
                ) | (KeyCode::Insert, KeyModifiers::SHIFT)
            )
        {
            return windows_clipboard::text()
                .map_or(ReedlineEvent::None, |text| paste_into_draft(&text));
        }
        if let TermEvent::Key(key) = &event
            && key.code == KeyCode::Esc
            && let Some(menu) = &mut self.view.lock().unwrap().disk_menu
        {
            menu.rows = None;
        }
        if let TermEvent::Key(key) = &event
            && key.modifiers.is_empty()
            && matches!(key.code, KeyCode::PageUp | KeyCode::PageDown)
            && self
                .view
                .lock()
                .unwrap()
                .live_reply
                .as_ref()
                .is_some_and(|reply| reply.open)
        {
            let command = if key.code == KeyCode::PageUp {
                "activity-prev"
            } else {
                "activity-next"
            };
            return ReedlineEvent::ExecuteHostCommand(command.into());
        }
        // Conversion was already validated by Reedline. Keep its default
        // keyboard handling, in particular PageUp/PageDown when closed.
        let Ok(raw) = ReedlineRawEvent::try_from(event) else {
            return ReedlineEvent::None;
        };
        match self.inner.parse_event(raw) {
            ReedlineEvent::Enter => enter_for(&self.view.lock().unwrap().typed),
            other => other,
        }
    }

    fn edit_mode(&self) -> PromptEditMode {
        self.inner.edit_mode()
    }
}

/// A line that ends in `\` goes on to the next.
struct Continues(Shared, bool);

struct SentHighlight(Shared, ExampleHighlighter);

impl Highlighter for SentHighlight {
    fn highlight(&self, line: &str, cursor: usize) -> StyledText {
        if !self.0.lock().unwrap().sending {
            return self.1.highlight(line, cursor);
        }
        // Reedline leaves a blank row on submit. Draw the message after
        // read_line returns, so wrapping never changes the editable buffer.
        StyledText::new()
    }
}

impl Validator for Continues {
    fn validate(&self, line: &str) -> ValidationResult {
        if line.ends_with('\\') {
            ValidationResult::Incomplete
        } else {
            let text = line.trim();
            let mut view = self.0.lock().unwrap();
            // Commit the collapsed reply on the editor's final paint.
            // Neither the preview nor its draft is appended a second time.
            if let Some(reply) = &mut view.live_reply {
                reply.close();
            }
            view.sending = self.1
                && !text.is_empty()
                && (line.contains('\n')
                    || (!text.starts_with('!')
                        && (!text.starts_with('/') || text.starts_with("//"))));
            ValidationResult::Complete
        }
    }
}

fn editor(view: &Shared, color: bool, history: PathBuf) -> Reedline {
    let mut keys = default_emacs_keybindings();
    keys.add_binding(
        KeyModifiers::CONTROL,
        KeyCode::Char('a'),
        ReedlineEvent::Edit(vec![EditCommand::SelectAll]),
    );
    for (modifiers, key) in [
        (KeyModifiers::CONTROL, KeyCode::Char('o')),
        (KeyModifiers::NONE, KeyCode::F(2)),
    ] {
        keys.add_binding(
            modifiers,
            key,
            ReedlineEvent::ExecuteHostCommand("activity-toggle".into()),
        );
    }
    keys.add_binding(
        KeyModifiers::NONE,
        KeyCode::Tab,
        ReedlineEvent::UntilFound(vec![
            ReedlineEvent::Menu(MENU.into()),
            ReedlineEvent::MenuNext,
        ]),
    );
    keys.add_binding(
        KeyModifiers::SHIFT,
        KeyCode::BackTab,
        ReedlineEvent::MenuPrevious,
    );
    // `/` and `@` open the menu as they are typed. It stays empty, and closed, where neither
    // starts a command or a file name.
    for c in ['/', '@'] {
        for modifiers in [KeyModifiers::NONE, KeyModifiers::SHIFT] {
            keys.add_binding(
                modifiers,
                KeyCode::Char(c),
                ReedlineEvent::Multiple(vec![
                    ReedlineEvent::Edit(vec![EditCommand::InsertChar(c)]),
                    ReedlineEvent::Menu(MENU.into()),
                ]),
            );
        }
    }
    for modifiers in [KeyModifiers::ALT, KeyModifiers::SHIFT] {
        keys.add_binding(
            modifiers,
            KeyCode::Enter,
            ReedlineEvent::Edit(vec![EditCommand::InsertNewline]),
        );
    }
    // The popup is one column. Left/Right edit the input; Up/Down still pick
    // an item. The IDE menu's offset is clamped at column zero, so pin it
    // there rather than sliding the popup sideways with the editing caret.
    keys.add_binding(
        KeyModifiers::NONE,
        KeyCode::Left,
        ReedlineEvent::Edit(vec![EditCommand::MoveLeft { select: false }]),
    );
    keys.add_binding(
        KeyModifiers::NONE,
        KeyCode::Right,
        ReedlineEvent::UntilFound(vec![
            ReedlineEvent::HistoryHintComplete,
            ReedlineEvent::Edit(vec![EditCommand::MoveRight { select: false }]),
        ]),
    );
    let menu = IdeMenu::default()
        .with_input_mode(InputMode::FullBuffer)
        .with_cursor_offset(-i16::MAX)
        .with_max_completion_height(MENU_ROWS)
        .with_max_description_height(1)
        .with_max_description_width(78)
        .with_padding(2)
        .with_name(MENU)
        .with_marker("› ")
        .with_text_style(Style::new())
        .with_selected_text_style(Style::new().fg(Color::Fixed(16)).on(Color::Fixed(ACCENT)))
        .with_description_text_style(Style::new().dimmed())
        .with_match_text_style(Style::new().bold())
        .with_selected_match_text_style(
            Style::new()
                .bold()
                .fg(Color::Fixed(16))
                .on(Color::Fixed(ACCENT)),
        );
    if let Some(dir) = history.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // What was typed can be as private as the keys beside it: readable by its owner alone.
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let _ = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&history);
        let _ = std::fs::set_permissions(&history, std::fs::Permissions::from_mode(0o600));
    }
    let history: Box<FileBackedHistory> = match FileBackedHistory::with_file(1000, history) {
        Ok(file) => Box::new(file),
        Err(_) => Box::new(FileBackedHistory::new(1000).expect("an in-memory history")),
    };
    Reedline::create()
        .with_edit_mode(Box::new(Keys {
            inner: Emacs::new(keys),
            view: view.clone(),
        }))
        .with_completer(Box::new(Complete { view: view.clone() }))
        .with_menu(ReedlineMenu::EngineCompleter(Box::new(menu)))
        .with_history(history)
        .with_history_exclusion_prefix(Some(" ".into()))
        .with_validator(Box::new(Continues(view.clone(), color)))
        .with_highlighter(Box::new(SentHighlight(
            view.clone(),
            ExampleHighlighter::new(vec![]),
        )))
        .with_status_line(Box::new(Footer {
            view: view.clone(),
            color,
        }))
        .with_ansi_colors(color)
        .with_visual_selection_style(Style::new().reverse())
        // The native Windows event backend does not decode bracketed markers
        // from console records. Read the clipboard directly on its paste chord.
        .use_bracketed_paste(!cfg!(windows))
}

/// Keep the terminal in raw mode only while the live approval can be answered.
/// The event feed must stay live while waiting: the run can expire without a key.
struct PendingApproval(u64);

impl PendingApproval {
    fn open(id: u64) -> std::io::Result<Self> {
        terminal::enable_raw_mode()?;
        Ok(Self(id))
    }

    fn poll(&self) -> std::io::Result<Option<Answer>> {
        if term::poll(Duration::ZERO)? {
            return Ok(approval_key(term::read()?));
        }
        Ok(None)
    }
}

impl Drop for PendingApproval {
    fn drop(&mut self) {
        let _ = terminal::disable_raw_mode();
    }
}

fn approval_key(event: TermEvent) -> Option<Answer> {
    let TermEvent::Key(key) = event else {
        return None;
    };
    if key.kind != KeyEventKind::Press {
        return None;
    }
    match key.code {
        KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => Some(Answer::Stop),
        KeyCode::Char('y' | 'Y')
            if key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT =>
        {
            Some(Answer::Yes)
        }
        KeyCode::Char('n' | 'N') | KeyCode::Enter | KeyCode::Esc => Some(Answer::No),
        _ => None,
    }
}

/// A secret typed or pasted without showing it. `None` when cancelled.
pub(crate) fn read_secret() -> Option<String> {
    let mut err = std::io::stderr();
    let _ = err.flush();
    if !std::io::stdin().is_terminal() || terminal::enable_raw_mode().is_err() {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).ok()?;
        return Some(line.trim().to_string());
    }
    let _ = execute!(err, crossterm::event::EnableBracketedPaste);
    let mut secret = String::new();
    let done = loop {
        match term::read() {
            Ok(TermEvent::Paste(text)) => {
                let text = text.trim();
                secret.push_str(text);
                let _ = write!(err, "{}", "•".repeat(text.chars().count()));
            }
            Ok(TermEvent::Key(key)) if key.kind == KeyEventKind::Press => match key.code {
                KeyCode::Enter => break true,
                KeyCode::Esc => break false,
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => break false,
                KeyCode::Backspace => {
                    if secret.pop().is_some() {
                        let _ = write!(err, "\x08 \x08");
                    }
                }
                KeyCode::Char(c) => {
                    secret.push(c);
                    let _ = write!(err, "•");
                }
                _ => {}
            },
            Ok(_) => {}
            Err(_) => break false,
        }
        let _ = err.flush();
    };
    let _ = execute!(err, crossterm::event::DisableBracketedPaste);
    let _ = terminal::disable_raw_mode();
    eprintln!();
    done.then(|| secret.trim().to_string())
}

/// The line under a run in progress: what it is doing and for how long.
struct Spinner {
    on: bool,
    shown: bool,
    last_text: String,
    since: Instant,
    doing: String,
    color: bool,
    updates: VecDeque<String>,
    displayed: usize,
}

impl Drop for Spinner {
    fn drop(&mut self) {
        self.clear();
    }
}

impl Spinner {
    fn draw(&mut self, counts: &activity::Counts) {
        if !self.on {
            return;
        }
        let mut output = String::new();
        if !self.shown {
            output.push_str("\x1b[?25l");
            let (cols, height) = terminal::size().unwrap_or((80, 24));
            let max_rows = (height as usize).saturating_sub(5);
            let mut rows = VecDeque::new();
            for message in self.updates.iter().rev() {
                let lines = markdown::render(
                    message,
                    (cols as usize).saturating_sub(6).min(112),
                    self.color,
                );
                for line in lines.into_iter().rev().take(max_rows - rows.len()) {
                    rows.push_front(line);
                }
                if rows.len() == max_rows {
                    break;
                }
            }
            self.displayed = rows.len();
            for row in rows {
                output.push_str(&format!("  {row}\r\n"));
            }
        }
        let secs = self.since.elapsed().as_secs();
        let mut detail = counts.description();
        if !detail.is_empty() {
            detail.insert_str(0, " · ");
        }
        let text = one_line(
            &format!("{}{detail} · {secs}s · ctrl-c stops", self.doing),
            width().saturating_sub(6),
        );
        // A terminal can present each write. Never blank a live status before replacing it.
        if self.shown && text == self.last_text {
            return;
        }
        if self.color {
            if self.shown {
                output.push_str("\r\x1b[4C");
            } else {
                output.push_str(&format!("  \x1b[38;5;{ACCENT}m●\x1b[0m "));
            }
            output.push_str(&format!("\x1b[2m{text}\x1b[0m\x1b[K"));
        } else {
            output.push_str(&format!("\r  * {text}\x1b[K"));
        }
        self.last_text = text;
        let _ = std::io::stderr().lock().write_all(output.as_bytes());
        self.shown = true;
    }

    fn update(&mut self, message: &str, counts: &activity::Counts) {
        let message = message.trim();
        if message.is_empty() || self.updates.back().is_some_and(|s| s == message) {
            return;
        }
        // Hold the previous progress block on screen until the new one is ready.
        eprint!("\x1b[?2026h");
        self.erase();
        self.updates.push_back(message.to_owned());
        let limit = terminal::size().map_or(24, |(_, h)| h as usize);
        while self.updates.len() > limit {
            self.updates.pop_front();
        }
        self.draw(counts);
        eprint!("\x1b[?2026l");
    }

    fn erase(&mut self) {
        if self.shown {
            if self.displayed > 0 {
                eprint!("\x1b[{}A", self.displayed);
            }
            eprint!("\r\x1b[J");
            self.shown = false;
        }
    }

    fn clear(&mut self) {
        if self.shown {
            self.erase();
            eprint!("\x1b[?25h");
            let _ = std::io::stderr().flush();
        }
    }
}

struct Chat {
    permission_path: PathBuf,
    h: Harness,
    paint: Paint,
    color: bool,
    view: Shared,
    cwd: PathBuf,
    /// The session messages go to; none until the first message opens one.
    session: Option<String>,
    /// Parsed launch options, also used for new sessions opened later in this chat.
    start: StartRequest,
    /// Effective permission for the selected session.
    /// `auto` or `ask`.
    autonomy: String,
    /// What changes about the session with the next message to it.
    pending: Changes,
    verbose: bool,
    progress: bool,
    /// The choices of the question the last run ended on, for an answer by number.
    choices: Vec<String>,
    /// Ctrl-C pressed at an empty prompt: a second one quits.
    quitting: bool,
}

/// Keep the interactive preference in Sage's data directory, outside the project.
fn chat_permission(path: &Path, ask: bool) -> Option<String> {
    if ask {
        return Some("ask".into());
    }
    match std::fs::read_to_string(path) {
        Ok(value) if value.trim() == "auto" => Some("auto".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        _ => Some("ask".into()),
    }
}

/// With no explicit or global choice, preserve the session's permission.
fn resume_permission<'a>(requested: Option<&'a str>, events: &'a [Event]) -> &'a str {
    if let Some(mode @ ("auto" | "ask")) = requested {
        return mode;
    }
    events
        .iter()
        .rev()
        .find_map(|event| match &event.kind {
            EventKind::SessionStart { autonomy, .. }
            | EventKind::Settings {
                autonomy: Some(autonomy),
                ..
            } => Some(autonomy.as_str()),
            _ => None,
        })
        .filter(|mode| matches!(*mode, "auto" | "ask"))
        .unwrap_or("ask")
}

impl Chat {
    fn note(&self, text: &str) {
        eprintln!("  {}", self.paint.dim(text));
    }

    fn ok(&self, text: &str) {
        eprintln!(
            "  {} {text}",
            self.paint.wrap(&format!("38;5;{ACCENT}"), "✓")
        );
    }

    fn fail(&self, text: &str) {
        eprintln!("  {} {text}", self.paint.red("✗"));
    }

    fn accent(&self, text: &str) -> String {
        self.paint.wrap(&format!("38;5;{ACCENT}"), text)
    }

    fn meta(&self) -> Option<SessionMeta> {
        self.session.as_deref().and_then(|id| self.h.meta(id).ok())
    }

    /// The provider and model the next message goes to, as far as is known before it is sent.
    fn target(&self) -> (Option<String>, Option<String>) {
        if let Some(meta) = self.meta() {
            let provider = self.pending.provider.clone().unwrap_or(meta.provider);
            let model = self
                .pending
                .model
                .clone()
                .or_else(|| self.pending.provider.is_none().then_some(meta.model));
            return (Some(provider), model);
        }
        let state = self.h.state();
        let provider = self.start.provider.clone().or(state.provider.clone());
        let model = self.start.model.clone().or_else(|| {
            if self.start.provider.is_none() || self.start.provider == state.provider {
                state.model.clone()
            } else {
                state
                    .providers
                    .iter()
                    .find(|p| Some(&p.id) == provider.as_ref())
                    .and_then(|p| p.models.first().cloned())
            }
        });
        (provider, model)
    }

    fn effort_label(&self) -> String {
        let effort = self
            .pending
            .effort
            .clone()
            .or_else(|| self.meta().map(|m| m.effort))
            .or(self.start.effort.clone())
            .unwrap_or_else(|| self.h.state().effort);
        if effort.starts_with("ratchet") {
            "auto".into()
        } else {
            effort
        }
    }

    fn refresh(&self) {
        let state = self.h.state();
        let (provider, model) = self.target();
        let mut parts = Vec::new();
        match (&provider, &model) {
            (Some(p), Some(m)) => parts.push(format!("{m} via {p}")),
            (Some(p), None) => parts.push(format!("via {p}")),
            _ => parts.push("no key yet: /connect".into()),
        }
        parts.push(format!("effort {}", self.effort_label()));
        parts.push(format!("permissions {}", self.autonomy));
        parts.push(tilde(&self.cwd));
        if let Some(meta) = self.meta() {
            parts.push(format!("session {}", short(&meta.id)));
        } else {
            parts.push("new session".into());
        }
        let models = state
            .providers
            .iter()
            .find(|p| Some(&p.id) == provider.as_ref())
            .map(|p| p.models.clone())
            .unwrap_or_default();
        let providers = state
            .providers
            .iter()
            .map(|p| {
                let key = if p.has_key { "key set" } else { "no key" };
                (p.id.clone(), format!("{} · {key}", p.name))
            })
            .collect();
        let mut view = self.view.lock().unwrap();
        let live_reply = view.live_reply.take();
        *view = View {
            live_reply,
            cwd: self.cwd.clone(),
            typed: String::new(),
            sending: false,
            footer: parts,
            reanchoring: false,
            providers,
            models,
            disk_menu: Some(DiskMenu {
                h: self.h.clone(),
                rows: None,
            }),
        };
    }

    fn effort_row(&self) -> String {
        let mode = match self.start.mode.as_deref() {
            Some(mode) if mode != "sage" => format!(" · mode {mode}"),
            _ => String::new(),
        };
        format!(
            "{}{mode} · permissions {}",
            self.effort_label(),
            self.autonomy
        )
    }

    #[cfg(windows)]
    fn update_banner(&self) {
        use std::os::windows::io::AsRawHandle;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn ReadConsoleOutputCharacterW(
                handle: *mut std::ffi::c_void,
                buf: *mut u16,
                len: u32,
                coord: u32,
                read: *mut u32,
            ) -> i32;
        }
        let Ok((cols, rows)) = terminal::size() else {
            return;
        };
        let mut buf = vec![0u16; usize::from(cols.min(100))];
        let handle = std::io::stderr().as_raw_handle();
        let mut read = 0;
        for y in 0..rows {
            // SAFETY: stderr stays open, the buffer has len writable UTF-16
            // units, and read is a writable DWORD. COORD packs x=0 and y.
            if unsafe {
                ReadConsoleOutputCharacterW(
                    handle,
                    buf.as_mut_ptr(),
                    buf.len() as u32,
                    u32::from(y) << 16,
                    &mut read,
                )
            } == 0
            {
                return;
            }
            let line = String::from_utf16_lossy(&buf[..read as usize]);
            let Some(rest) = line.strip_prefix("│   effort  ") else {
                continue;
            };
            let Some((old, _)) = rest.split_once('│') else {
                continue;
            };
            if !old.contains(" · permissions ") {
                continue;
            }
            let label = self.effort_row();
            if label.width() > old.width() {
                return;
            }
            let padding = " ".repeat(old.width().saturating_sub(label.width()));
            eprint!("\x1b7\x1b[{};13H{label}{padding}\x1b8", y + 1);
            return;
        }
    }

    #[cfg(not(windows))]
    fn update_banner(&self) {}

    fn banner(&self) {
        let state = self.h.state();
        let (provider, model) = self.target();
        let inner = width().saturating_sub(1).min(78) - 4;
        let rows: Vec<(String, String)> = vec![
            (
                format!("◆ Sage {}", state.version),
                self.paint
                    .bold(&self.accent(&format!("◆ Sage {}", state.version))),
            ),
            (
                "  an agent harness for cheap reasoning models".into(),
                self.paint
                    .dim("  an agent harness for cheap reasoning models"),
            ),
            (String::new(), String::new()),
            {
                let text = match (&provider, &model) {
                    (Some(p), Some(m)) => format!("{m} via {p}"),
                    (Some(p), None) => format!("via {p}"),
                    _ => "no provider has a key yet".into(),
                };
                (
                    format!("  model   {text}"),
                    format!("  {}   {text}", self.paint.dim("model")),
                )
            },
            {
                let text = self.effort_row();
                (
                    format!("  effort  {text}"),
                    format!("  {}  {text}", self.paint.dim("effort")),
                )
            },
            {
                let text = tilde(&self.cwd);
                (
                    format!("  folder  {text}"),
                    format!("  {}  {text}", self.paint.dim("folder")),
                )
            },
        ];
        for row in rounded_box(rows, inner, &self.paint) {
            eprintln!("{row}");
        }
        if provider.is_none() {
            eprintln!(
                "  {} {} adds a key, for example {}",
                self.paint.yellow("!"),
                self.accent("/connect <provider>"),
                self.accent("/connect openrouter"),
            );
        }
        for hint in [
            "Type a task, or / for commands · @ attaches a file · ! runs a shell command",
            "Ctrl+O activity · Ctrl+C stop · Ctrl+D quit · End a line with \\ to continue",
            #[cfg(windows)]
            "Ctrl+A select draft · Alt+V paste all lines without sending",
        ] {
            for line in markdown::literal(hint, width().saturating_sub(4)) {
                eprintln!("  {}", self.paint.dim(&line));
            }
        }
    }

    fn help(&self) {
        eprintln!();
        for c in COMMANDS {
            let name = format!("/{} {}", c.name, c.args);
            eprintln!(
                "  {:<30} {}",
                self.accent(&format!("{name:<30}")),
                self.paint.dim(c.about)
            );
        }
        eprintln!();
        for (key, about) in [
            ("@path", "attach a file to the message (Tab completes)"),
            (
                "!command",
                "run a shell command yourself; the model does not see it",
            ),
            ("Tab", "complete a command, an argument or a path"),
            ("Ctrl-O, F2", "open or close Activity for the latest reply"),
            ("PgUp, PgDn", "page through Activity while it is open"),
            ("Ctrl-R", "search earlier messages"),
            ("Alt-Enter, \\", "new line"),
            ("Ctrl-A", "select the whole draft"),
            #[cfg(windows)]
            ("Alt-V", "paste the Windows clipboard without sending"),
            ("Ctrl-C", "stop a run; twice at an empty prompt quits"),
            ("Ctrl-D", "quit"),
        ] {
            eprintln!(
                "  {}  {}",
                self.accent(&format!("{key:<29}")),
                self.paint.dim(about)
            );
        }
        eprintln!();
    }

    /// Runs one line: a command, a shell command, or a message.
    async fn line(&mut self, text: &str, sent: Option<SentMessage>) -> Flow {
        let multiline = text.contains('\n');
        let text = text.trim();
        // A pasted multiline draft is data, never a slash or shell command.
        if !multiline {
            if let Some(command) = text.strip_prefix('!') {
                self.shell(command.trim());
                return Flow::Go;
            }
            if text.starts_with('/') && !text.starts_with("//") {
                return self.command(text).await;
            }
        }
        self.message(text, sent).await;
        Flow::Go
    }

    async fn command(&mut self, text: &str) -> Flow {
        let body = text.trim_start_matches('/');
        let (name, arg) = body.split_once(char::is_whitespace).unwrap_or((body, ""));
        let arg = arg.trim();
        match name {
            "help" | "?" | "commands" => self.help(),
            "exit" | "quit" | "q" => return Flow::Quit,
            "new" | "reset" => {
                self.view.lock().unwrap().live_reply = None;
                self.session = None;
                self.pending = Changes::default();
                self.choices.clear();
                self.ok("new session: your next message starts it");
            }
            "clear" => {
                eprint!("\x1b[2J\x1b[3J\x1b[H");
                self.view.lock().unwrap().live_reply = None;
                self.session = None;
                self.pending = Changes::default();
                self.choices.clear();
                self.banner();
            }
            "sessions" | "history" => self.sessions(),
            "resume" | "continue" => self.resume(arg),
            "rename" => match (&self.session, arg) {
                (None, _) => self.fail("no session yet: the first message starts one"),
                (Some(_), "") => self.fail("usage: /rename <title>"),
                (Some(id), title) => match self.h.rename(id, title) {
                    Ok(meta) => self.ok(&format!("renamed: {}", meta.title)),
                    Err(e) => self.fail(&e),
                },
            },
            "connect" | "login" | "key" => self.connect(arg),
            "provider" | "providers" => self.provider(arg),
            "model" | "models" => self.model(arg),
            "effort" => self.effort(arg),
            // Not in the menu or /help: a developer option (docs/DESIGN.md, "Developer commands").
            "mode" => self.mode(arg),
            "permissions" | "autonomy" => self.permissions(arg),
            "skills" | "skill" => self.skills(arg),
            "goal" => self.message(text, None).await,
            "init" => self.message(INIT, None).await,
            "cd" => self.cd(arg),
            "diff" => self.diff(),
            "status" => self.status(),
            "cost" | "stats" | "usage" => self.cost(),
            "copy" => self.copy_question(arg),
            "reply" => match self.activity_reply(arg) {
                Ok(Some(a)) => activity::print_reply(&a.events, width(), &self.paint),
                Ok(None) => self.note("No completed replies yet."),
                Err(e) => self.fail(&e),
            },
            "details" | "activity" | "tools" => match self.activity_reply(arg) {
                Ok(Some(a)) => eprintln!(
                    "{}",
                    activity::inline_block(
                        &a.events,
                        a.reply,
                        a.total,
                        width(),
                        &self.paint,
                        self.verbose,
                    )
                ),
                Ok(None) => self.note("No completed replies yet."),
                Err(e) => self.fail(&e),
            },
            "progress" => {
                let enabled = match arg {
                    "" => !self.progress,
                    "on" => true,
                    "off" => false,
                    _ => {
                        self.fail("Use /progress, /progress on or /progress off.");
                        return Flow::Go;
                    }
                };
                self.progress = enabled;
                let path = PathBuf::from(self.h.state().data_dir).join("cli-progress.txt");
                let value = if enabled { "on" } else { "off" };
                self.ok(&format!("Midway messages {value}"));
                if let Err(e) = std::fs::write(path, value) {
                    self.fail(&format!(
                        "Changed for this session only. Could not save preference ({e})"
                    ));
                }
            }
            "verbose" => {
                self.verbose = !self.verbose;
                self.ok(if self.verbose {
                    "verbose: reasoning and every observation are shown"
                } else {
                    "verbose off"
                });
            }
            other => {
                let close = close_commands(other);
                if close.is_empty() {
                    self.fail(&format!("no command /{other}: /help lists them"));
                } else {
                    self.fail(&format!(
                        "no command /{other}; did you mean {}?",
                        close.join(", ")
                    ));
                }
            }
        }
        Flow::Go
    }

    fn sessions(&self) {
        let all = self.h.list();
        if all.is_empty() {
            self.note("no sessions yet");
            return;
        }
        for m in all.iter().take(15) {
            let here = if Some(&m.id) == self.session.as_ref() {
                self.accent("●")
            } else {
                " ".into()
            };
            let closed = m
                .why_closed
                .as_deref()
                .map(|why| format!(" [read-only: {why}]"))
                .unwrap_or_default();
            eprintln!(
                "  {here} {}  {:<10} {:>3} turns  {}  {}{}",
                self.accent(&m.id),
                state_word(m),
                m.stats.turns,
                self.paint.dim(&one_line(&m.model, 24)),
                one_line(&m.title, 48),
                self.paint.dim(&closed),
            );
        }
        if all.len() > 15 {
            self.note(&format!("… and {} older", all.len() - 15));
        }
        self.note("/resume <id> continues one (the start of the id is enough)");
    }

    fn resume(&mut self, arg: &str) {
        let all = self.h.list();
        let found: Vec<&SessionMeta> = if arg.is_empty() {
            // The most recent one in this folder.
            all.iter()
                .filter(|m| m.why_closed.is_none() && Path::new(&m.cwd) == self.cwd)
                .take(1)
                .collect()
        } else {
            all.iter().filter(|m| m.id.starts_with(arg)).collect()
        };
        let meta = match found.as_slice() {
            [one] => (*one).clone(),
            [] if arg.is_empty() => {
                return self
                    .fail("no session to continue in this folder: /sessions lists them all");
            }
            [] => return self.fail(&format!("no session {arg}: /sessions lists them")),
            _ => {
                return self.fail(&format!(
                    "{arg} could be {} sessions: type more of the id",
                    found.len()
                ));
            }
        };
        if let Some(why) = &meta.why_closed {
            return self.fail(&format!(
                "{} can be read, not continued ({why}): sage show {}",
                meta.id, meta.id
            ));
        }
        let events = match self.h.events(&meta.id) {
            Ok(events) => events,
            Err(e) => return self.fail(&e),
        };
        self.view.lock().unwrap().live_reply = None;
        self.session = Some(meta.id.clone());
        self.autonomy = resume_permission(self.start.autonomy.as_deref(), &events).into();
        self.pending = Changes {
            autonomy: Some(self.autonomy.clone()),
            interactive: Some(true),
            max_turns: self.start.max_turns,
            time_budget_secs: self.start.time_budget_secs,
            ..Changes::default()
        };
        self.cwd = PathBuf::from(&meta.cwd);
        self.update_banner();
        self.ok(&format!(
            "continuing “{}” · {} turns · {}",
            meta.title,
            meta.stats.turns,
            tilde(&self.cwd)
        ));
        self.choices.clear();
        if let Some(last) = activity::replies(&events).last() {
            if let Some(labels) = last.iter().rev().find_map(|e| match &e.kind {
                EventKind::Question { choices, .. } => {
                    Some(choices.iter().map(|c| c.label.clone()).collect())
                }
                _ => None,
            }) {
                self.choices = labels;
            }
            self.present_reply(last.to_vec(), None);
        }
    }

    fn activity_reply(&self, arg: &str) -> Result<Option<ActivityData>, String> {
        let Some(id) = &self.session else {
            return Ok(None);
        };
        let events = self.h.events(id)?;
        let replies = activity::replies(&events);
        if replies.is_empty() {
            return Ok(None);
        }
        let index = if arg.is_empty() {
            replies.len() - 1
        } else if let Ok(n) = arg.trim_start_matches('#').parse::<usize>()
            && (1..=replies.len()).contains(&n)
        {
            n - 1
        } else {
            return Err(format!("Use a reply number from 1 to {}.", replies.len()));
        };
        Ok(Some(ActivityData {
            events: replies[index].to_vec(),
            reply: index + 1,
            total: replies.len(),
        }))
    }

    fn copy_question(&self, arg: &str) {
        let reply = match self.activity_reply(arg) {
            Ok(Some(reply)) => reply,
            Ok(None) => return self.note("No completed questions yet."),
            Err(e) => return self.fail(&e),
        };
        let Some(text) = reply.events.iter().find_map(|event| match &event.kind {
            EventKind::User { text, .. } => Some(text.as_str()),
            _ => None,
        }) else {
            return self.note("That reply has no saved question.");
        };
        if !std::io::stderr().is_terminal() {
            return self.fail("Copy requires an interactive terminal.");
        }
        // Clipboard support and maximum size vary by emulator. Leave room
        // for the protocol's base64 expansion within a 100 KiB control string.
        if text.len() > 64 * 1024 {
            return self.fail("That question is too large for terminal copy. Select it manually.");
        }
        match execute!(std::io::stderr(), CopyToClipboard::to_clipboard_from(text)) {
            Ok(()) => self.ok("Question sent to the terminal clipboard"),
            Err(e) => self.fail(&e.to_string()),
        }
    }

    fn present_reply(&self, events: Vec<Event>, sent: Option<SentMessage>) {
        let mut reply = LiveReply {
            events,
            question: None,
            open: false,
            page: 0,
            placement: ReplyPlacement::InPlace,
            verbose: self.verbose,
            color: self.paint.on,
            cache: None,
            detail_cache: activity::DetailCache::default(),
            answer_cache: activity::AnswerCache::default(),
        };
        let (w, h) = terminal::size().unwrap_or((80, 24));
        let columns = usize::from(w);
        let rows = usize::from(h);
        let body = reply.answer_cache.rows(&reply.events, columns, &self.paint);
        let body_rows = body.len();
        let body_at_minimum_width = LiveReply::viewport_rows(body.iter(), 46);
        let sent = sent.filter(|sent| {
            let at_width = sent_rows(&sent.text, columns);
            let question_at_minimum_width =
                LiveReply::viewport_rows(at_width.iter(), 48).max(sent_rows(&sent.text, 48).len());
            sent.can_repaint((w, h))
                && columns >= 48
                && rows > sent.rows + body_rows + 6
                && question_at_minimum_width + body_at_minimum_width + 8 <= 16
        });
        let fits = sent.is_some() || LiveReply::detail_room(columns, rows, body_rows, 0).is_some();
        if !std::io::stderr().is_terminal() || !fits {
            eprintln!("{}", reply.static_block());
            reply.commit();
        } else if let Some(sent) = sent {
            // The cleared spinner was one row below this message. Redraw
            // this recent turn as one unit; never redraw older scrollback.
            eprint!("\x1b[{}A\r", sent.rows + 1);
            reply.question = Some(sent.text);
        }
        self.view.lock().unwrap().live_reply = Some(reply);
    }

    fn activity_key(&self, command: &str) -> bool {
        if !matches!(
            command,
            "activity-toggle" | "activity-prev" | "activity-next"
        ) {
            return false;
        }
        if let Some(reply) = &mut self.view.lock().unwrap().live_reply {
            match command {
                "activity-toggle" if reply.open => reply.close(),
                "activity-toggle" => reply.open = true,
                "activity-prev" if reply.open => reply.page = reply.page.saturating_sub(1),
                "activity-next" if reply.open => reply.page = reply.page.saturating_add(1),
                _ => {}
            }
        }
        true
    }

    fn connect(&mut self, arg: &str) {
        let state = self.h.state();
        let mut words = arg.split_whitespace();
        let Some(first) = words.next() else {
            for p in &state.providers {
                let key = if p.has_key {
                    self.accent("key set")
                } else {
                    self.paint.dim("no key ")
                };
                eprintln!(
                    "  {:<12} {key}  {}",
                    p.id,
                    self.paint.dim(&format!("{} · {}", p.name, p.key_env))
                );
            }
            self.note("/connect <provider> stores a key · /connect <base-url> <model> adds an OpenAI-compatible endpoint (Ollama, vLLM, LM Studio)");
            return;
        };
        if first.starts_with("http://") || first.starts_with("https://") {
            let models: Vec<String> = words.map(String::from).collect();
            if models.is_empty() {
                return self
                    .fail("name the model too: /connect http://localhost:11434/v1 qwen3-coder");
            }
            let name = first
                .split("://")
                .nth(1)
                .and_then(|rest| rest.split(['/', ':']).next())
                .unwrap_or("custom")
                .to_string();
            eprint!("  API key for {name} (hidden; Enter for none): ");
            let Some(key) = tokio::task::block_in_place(read_secret) else {
                return self.note("cancelled");
            };
            match self.h.add_provider(&name, first, &models, &key) {
                Ok(id) => {
                    self.use_provider(&id, Some(models[0].clone()));
                    self.ok(&format!("added {id}: {} via {first}", models[0]));
                }
                Err(e) => self.fail(&e),
            }
            return;
        }
        if words.next().is_some() {
            return self.fail(&format!(
                "type /connect {first} alone: the key is then asked for, hidden (this line was not saved)"
            ));
        }
        let Some(info) = state.providers.iter().find(|p| p.id == first) else {
            return self.fail(&format!(
                "no provider {first}; one of: {}",
                state
                    .providers
                    .iter()
                    .map(|p| p.id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        };
        eprint!(
            "  API key for {} (hidden; Enter on nothing cancels): ",
            info.name
        );
        let key = match tokio::task::block_in_place(read_secret) {
            Some(key) if !key.is_empty() => key,
            _ => return self.note("nothing changed"),
        };
        match self.h.set_key(&info.id, &key) {
            Ok(()) => {
                self.ok(&format!(
                    "key for {} stored in {} (only you can read it)",
                    info.name,
                    tilde(Path::new(&state.data_dir).join("config.json").as_path())
                ));
                let keyed = |id: &Option<String>| {
                    id.as_ref()
                        .and_then(|id| state.providers.iter().find(|p| &p.id == id))
                        .is_some_and(|p| p.has_key)
                };
                if !keyed(&self.start.provider) && !keyed(&state.provider) {
                    self.use_provider(&info.id, None);
                    let (_, model) = self.target();
                    self.ok(&format!(
                        "using {} via {}",
                        model.unwrap_or_default(),
                        info.id
                    ));
                } else if self.target().0.as_deref() != Some(&info.id) {
                    self.note(&format!("/provider {} switches to it", info.id));
                }
            }
            Err(e) => self.fail(&e),
        }
    }

    /// Switches to `provider` (and `model`) here and as the default from now on.
    fn use_provider(&mut self, provider: &str, model: Option<String>) {
        self.start.provider = Some(provider.to_string());
        self.start.model = model.clone();
        if self.session.is_some() {
            self.pending.provider = Some(provider.to_string());
            self.pending.model = model.clone();
        }
        if let Err(e) = self.h.set_defaults(Some(provider.to_string()), model, None) {
            self.fail(&format!("could not save it as the default: {e}"));
        }
    }

    fn provider(&mut self, arg: &str) {
        let state = self.h.state();
        let (current, _) = self.target();
        if arg.is_empty() {
            for p in &state.providers {
                let mark = if Some(&p.id) == current.as_ref() {
                    self.accent("●")
                } else {
                    " ".into()
                };
                let key = if p.has_key {
                    self.accent("key set")
                } else {
                    self.paint.dim("no key ")
                };
                eprintln!(
                    "  {mark} {:<12} {key}  {}",
                    p.id,
                    self.paint.dim(&one_line(
                        &format!("{} · {}", p.name, p.models.join(", ")),
                        70
                    ))
                );
            }
            self.note("/provider <id> switches · /connect <id> adds a key");
            return;
        }
        let Some(info) = state.providers.iter().find(|p| p.id == arg) else {
            return self.fail(&format!("no provider {arg}: /provider lists them"));
        };
        if !info.has_key {
            return self.fail(&format!(
                "{} has no key yet: /connect {}",
                info.name, info.id
            ));
        }
        self.use_provider(&info.id, None);
        let (_, model) = self.target();
        self.ok(&format!(
            "provider {}{}",
            info.id,
            model.map(|m| format!(" · model {m}")).unwrap_or_default()
        ));
        if self.session.is_some() {
            self.note("this session goes on there with your next message");
        }
    }

    fn model(&mut self, arg: &str) {
        let (provider, current) = self.target();
        let Some(provider) = provider else {
            return self.fail("no provider has a key yet: /connect <provider>");
        };
        if arg.is_empty() {
            let models = self.view.lock().unwrap().models.clone();
            for m in &models {
                let mark = if Some(m) == current.as_ref() {
                    self.accent("●")
                } else {
                    " ".into()
                };
                eprintln!("  {mark} {m}");
            }
            if current.as_ref().is_some_and(|c| !models.contains(c)) {
                eprintln!("  {} {}", self.accent("●"), current.unwrap_or_default());
            }
            self.note(&format!(
                "/model <name> switches; any model {provider} serves will do"
            ));
            return;
        }
        self.use_provider(&provider, Some(arg.to_string()));
        self.ok(&format!("model {arg} via {provider}"));
    }

    fn effort(&mut self, arg: &str) {
        if arg.is_empty() {
            return self.note(&format!(
                "effort {} · /effort auto (recommended: it rises by itself when the task needs it), low, high or max",
                self.effort_label()
            ));
        }
        let value = match arg {
            "auto" | "ratchet" => "ratchet",
            "low" | "high" | "max" => arg,
            _ => return self.fail("effort is auto, low, high or max"),
        };
        self.start.effort = Some(value.into());
        if self.session.is_some() {
            self.pending.effort = Some(value.into());
        }
        let _ = self.h.set_defaults(None, None, Some(value.into()));
        self.update_banner();
        self.ok(&format!("effort {arg}"));
    }

    fn mode(&mut self, arg: &str) {
        match arg {
            "" => self.note(&format!(
                "mode {} · /mode sage or /mode default (for new sessions)",
                self.start.mode.as_deref().unwrap_or("sage")
            )),
            "sage" | "default" => {
                self.start.mode = Some(arg.into());
                self.update_banner();
                self.ok(&format!("mode {arg} for new sessions"));
                if self.session.is_some() {
                    self.note("this session keeps its mode: /new starts one in the new mode");
                }
            }
            _ => self.fail("mode is sage or default"),
        }
    }

    fn permissions(&mut self, arg: &str) {
        match arg {
            "" => self.note(&format!(
                "permissions {} · /permissions ask or auto saves the choice across all folders",
                self.autonomy
            )),
            "auto" | "ask" => {
                self.start.autonomy = Some(arg.into());
                self.autonomy = arg.into();
                if let Err(e) =
                    sage_core::resume::write_atomic(&self.permission_path, arg.as_bytes())
                {
                    self.fail(&format!(
                        "Permissions changed for this chat only. Could not save ({e})"
                    ));
                }
                self.update_banner();
                if self.session.is_some() {
                    self.pending.autonomy = Some(arg.into());
                }
                self.ok(if arg == "ask" {
                    "Sage asks before every edit and command"
                } else {
                    "Sage edits and runs commands without asking (it still asks before destructive ones)"
                });
            }
            _ => self.fail("permissions are auto or ask"),
        }
    }

    fn skills(&mut self, arg: &str) {
        let all = self.h.skills(Some(&self.cwd.to_string_lossy()));
        let on: Vec<String> = self.meta().map(|m| m.skills).unwrap_or_default();
        if arg.is_empty() {
            for s in &all {
                let mark = if on.contains(&s.name) || self.start.skills.contains(&s.name) {
                    self.accent("●")
                } else {
                    " ".into()
                };
                eprintln!("  {mark} {:<12} {}", s.name, self.paint.dim(&s.description));
            }
            self.note("/skills <name> switches one on with your next message; a project's .sage/skills adds its own");
            return;
        }
        for name in arg.split([',', ' ']).filter(|n| !n.is_empty()) {
            if !all.iter().any(|s| s.name == name) {
                self.fail(&format!("no skill {name}: /skills lists them"));
            } else if on.iter().chain(&self.start.skills).any(|s| s == name) {
                self.note(&format!("{name} is on already"));
            } else {
                self.start.skills.push(name.to_string());
                self.ok(&format!("{name} switches on with your next message"));
            }
        }
    }

    fn cd(&mut self, arg: &str) {
        if arg.is_empty() {
            return self.note(&format!("folder {}", tilde(&self.cwd)));
        }
        let path = expand(&self.cwd, arg);
        match sage_core::util::canonical(&path) {
            Ok(dir) if dir.is_dir() => {
                self.cwd = dir;
                self.update_banner();
                self.ok(&format!("folder {}", tilde(&self.cwd)));
                if self.session.take().is_some() {
                    self.pending = Changes::default();
                    self.choices.clear();
                    self.view.lock().unwrap().live_reply = None;
                    self.note("your next message starts a new session there");
                }
            }
            _ => self.fail(&format!("no folder {}", path.display())),
        }
    }

    fn diff(&self) {
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(&self.cwd)
                .args(args)
                .output()
                .ok()
                .filter(|out| out.status.success())
                .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
        };
        let Some(short) = git(&["status", "--short"]) else {
            return self.fail("not a git repository (or git is not installed)");
        };
        if short.trim().is_empty() {
            return self.note("nothing changed since the last commit");
        }
        let stat = git(&["diff", "--stat", "HEAD"]).unwrap_or_default();
        for line in stat.lines() {
            let painted = line
                .replace('+', &self.paint.green("+"))
                .replace('-', &self.paint.red("-"));
            eprintln!("  {painted}");
        }
        let untracked: Vec<&str> = short
            .lines()
            .filter_map(|l| l.strip_prefix("?? "))
            .collect();
        if !untracked.is_empty() {
            eprintln!(
                "  {} {}",
                self.paint.dim("new, untracked:"),
                untracked.join(", ")
            );
        }
    }

    fn status(&self) {
        let state = self.h.state();
        let (provider, model) = self.target();
        let row = |name: &str, value: String| {
            eprintln!("  {}  {value}", self.paint.dim(&format!("{name:<11}")))
        };
        row("version", state.version.clone());
        row("folder", tilde(&self.cwd));
        row(
            "model",
            match (&provider, &model) {
                (Some(p), Some(m)) => format!("{m} via {p}"),
                (Some(p), None) => format!("via {p}"),
                _ => "none: no provider has a key (/connect)".into(),
            },
        );
        row("effort", self.effort_label());
        if let Some(mode) = self.start.mode.as_deref().filter(|mode| *mode != "sage") {
            row("mode", mode.to_string());
        }
        row("permissions", self.autonomy.clone());
        match self.meta() {
            Some(meta) => {
                row(
                    "session",
                    format!("{} · {} · {} turns", meta.id, meta.title, meta.stats.turns),
                );
                if !meta.skills.is_empty() {
                    row("skills", meta.skills.join(", "));
                }
                if let Some(goal) = &meta.goal {
                    row(
                        "goal",
                        format!("{}{}", goal.text, if goal.met { " (met)" } else { "" }),
                    );
                }
            }
            None => row("session", "none yet: your next message starts one".into()),
        }
        if !self.start.skills.is_empty() {
            row("next skills", self.start.skills.join(", "));
        }
        row("data", tilde(Path::new(&state.data_dir)));
    }

    fn cost(&self) {
        match self.meta() {
            None => self.note("no session yet"),
            Some(meta) => {
                let printer = Printer {
                    paint: Paint { on: self.color },
                    verbose: false,
                    pending: None,
                    width: 0,
                };
                eprintln!(
                    "{}",
                    super::indent(&printer.stats_block(&meta.stats, meta.simulated), "  ", 8)
                );
            }
        }
    }

    fn shell(&self, command: &str) {
        if command.is_empty() {
            return self.fail("usage: !<command>, run in the session's folder");
        }
        #[cfg(windows)]
        let mut cmd = sage_core::util::windows_shell_command(command, &[]);
        #[cfg(not(windows))]
        let mut cmd = {
            let mut c = std::process::Command::new("sh");
            c.arg("-c").arg(command);
            c
        };
        match tokio::task::block_in_place(|| cmd.current_dir(&self.cwd).status()) {
            Ok(status) if status.success() => {}
            Ok(status) => self.note(&format!(
                "exit {}",
                status.code().map_or("by signal".into(), |c| c.to_string())
            )),
            Err(e) => self.fail(&e.to_string()),
        }
    }

    /// Sends a message to the session, or opens one with it.
    async fn message(&mut self, typed: &str, mut sent: Option<SentMessage>) {
        // A greeting is a UI interaction. Starting the project agent here would
        // eagerly gather workspace context and could even run preflight checks.
        if self.choices.is_empty()
            && self.start.goal.is_none()
            && self.start.skills.is_empty()
            && greeting(typed)
        {
            eprintln!("\n  Hello! What would you like to work on?");
            return;
        }
        let mut text = typed.to_string();
        if let Ok(n) = text.trim().parse::<usize>()
            && (1..=self.choices.len()).contains(&n)
        {
            text = self.choices[n - 1].clone();
            sent = None;
            eprintln!("  {}", self.paint.dim(&format!("→ {text}")));
        }
        self.choices.clear();
        let files = attachments(&text, &self.cwd);
        let Some(id) = self.session.clone() else {
            let req = StartRequest {
                cwd: self.cwd.to_string_lossy().into_owned(),
                task: text,
                autonomy: Some(self.autonomy.clone()),
                interactive: true,
                files,
                ..self.start.clone()
            };
            match self.h.start(req) {
                Ok(meta) => {
                    self.start.goal = None;
                    self.start.skills.clear();
                    self.session = Some(meta.id.clone());
                    self.pending = Changes::default();
                    self.follow(&meta.id, 0, sent).await;
                }
                Err(e) if e.contains("no provider has an API key") => {
                    self.fail("no provider has a key yet");
                    self.note("/connect <provider> adds one, for example /connect openrouter");
                }
                Err(e) => self.fail(&e),
            }
            return;
        };
        let before = self.h.last_event_seq(&id).unwrap_or(0);
        match self
            .h
            .send_with(&id, &text, &self.start.skills, &files, self.pending.clone())
        {
            Ok(()) => {
                self.pending = Changes::default();
                self.start.skills.clear();
                self.follow(&id, before, sent).await;
            }
            Err(e) => self.fail(&e),
        }
    }

    /// Shows the session's run until it ends. Ctrl-C stops it; approvals are asked for here.
    async fn follow(&mut self, id: &str, after: u64, mut sent: Option<SentMessage>) {
        if self.verbose {
            // Verbose output remains in the transcript between the question and reply.
            sent = None;
        }
        let (backlog, mut rx) = match self.h.subscribe_since(id, after) {
            Ok(feed) => feed,
            Err(e) => return self.fail(&e),
        };
        let mut printer = Printer {
            paint: Paint { on: self.color },
            verbose: self.verbose,
            pending: None,
            width: if self.verbose {
                0
            } else {
                width().saturating_sub(1)
            },
        };
        let started = Instant::now();
        let mut spinner = Spinner {
            on: std::io::stderr().is_terminal(),
            color: self.color,
            updates: VecDeque::new(),
            displayed: 0,
            shown: false,
            last_text: String::new(),
            since: started,
            doing: "starting".into(),
        };
        let mut queue: VecDeque<Event> = backlog.into();
        let mut events = Vec::new();
        let mut counts = activity::Counts::default();
        let mut last_seq = after;
        let mut stopping = false;
        let mut awaiting: Option<PendingApproval> = None;
        let mut tick = tokio::time::interval(Duration::from_millis(100));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut interrupt = Box::pin(tokio::signal::ctrl_c());
        eprintln!();
        spinner.draw(&counts);
        'run: loop {
            while let Some(ev) = queue.pop_front() {
                if ev.seq != 0 && ev.seq <= last_seq {
                    continue;
                }
                spinner.doing = match &ev.kind {
                    EventKind::TurnStart { .. } => "thinking".into(),
                    EventKind::Delta {
                        channel: Channel::Reasoning,
                        ..
                    } => "thinking".into(),
                    EventKind::Delta {
                        channel: Channel::Content,
                        ..
                    } => "writing".into(),
                    EventKind::StepStart { .. }
                    | EventKind::StepEnd { .. }
                    | EventKind::Watch { .. } => "working".into(),
                    EventKind::Retry { .. } => "retrying".into(),
                    _ => std::mem::take(&mut spinner.doing),
                };
                if ev.kind.transient() {
                    continue;
                }
                last_seq = last_seq.max(ev.seq);
                counts.record(&ev.kind);
                match &ev.kind {
                    EventKind::SessionStart { .. } | EventKind::User { .. } => {}
                    EventKind::Approval {
                        id: asked,
                        tool,
                        summary,
                        reason,
                        ..
                    } => {
                        sent = None;
                        spinner.clear();
                        eprintln!(
                            "    {} {} {}  {}",
                            self.paint.yellow("?"),
                            self.paint.bold(&markdown::clean(tool)),
                            markdown::clean(summary),
                            self.paint.dim(&format!("({})", markdown::clean(reason)))
                        );
                        match PendingApproval::open(*asked) {
                            Ok(pending) => {
                                // Start reading raw keys before showing the prompt; a
                                // quick Ctrl-C would otherwise be consumed by the tty.
                                awaiting = Some(pending);
                                eprint!(
                                    "      allow? {} {}  ",
                                    self.accent("[y]es"),
                                    self.paint.dim("[n]o · ctrl-c stops the run")
                                );
                                let _ = std::io::stderr().flush();
                            }
                            Err(_) => {
                                eprintln!("{}", self.paint.red("no (terminal input unavailable)"));
                                let _ = self.h.approve(id, *asked, false);
                            }
                        }
                    }
                    EventKind::ApprovalResolved { id: resolved, .. }
                        if awaiting
                            .as_ref()
                            .is_some_and(|pending| pending.0 == *resolved) =>
                    {
                        awaiting = None;
                        eprintln!("{}", self.paint.dim("resolved"));
                    }
                    EventKind::Question { choices, .. } => {
                        self.choices = choices.iter().map(|c| c.label.clone()).collect();
                    }
                    EventKind::Finish { .. } => {
                        if awaiting.take().is_some() {
                            eprintln!("{}", self.paint.dim("run ended"));
                        }
                        events.push(ev);
                        spinner.clear();
                        self.present_reply(events, sent);
                        return;
                    }
                    // Show/clear are local commands. They never emit a Finish.
                    EventKind::Goal {
                        state: GoalState::Shown | GoalState::Cleared,
                        ..
                    } => {
                        spinner.clear();
                        printer.print(&ev);
                        return;
                    }
                    EventKind::Model {
                        reasoning,
                        calls,
                        content,
                        ..
                    } => {
                        if self.verbose && !reasoning.trim().is_empty() {
                            spinner.clear();
                            for line in
                                markdown::literal(reasoning.trim(), width().saturating_sub(6))
                            {
                                eprintln!("    {}", self.paint.dim(&line));
                            }
                        }
                        if self.progress
                            && !calls.is_empty()
                            && !content.contains("<tool_call>")
                            && !calls.iter().any(|c| c.id.starts_with("text_"))
                        {
                            spinner.update(content, &counts);
                        }
                    }
                    EventKind::Error { .. } => {}
                    _ if self.verbose => {
                        spinner.clear();
                        printer.print(&ev);
                    }
                    _ => {}
                }
                events.push(ev);
            }
            tokio::select! {
                ev = rx.recv() => match ev {
                    Ok(ev) => queue.push_back(ev),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        // Transient text can overrun the channel. Recover persisted events
                        // so the disclosure, approval prompts and final reply stay complete.
                        if let Ok(missed) = self.h.events_since(id, last_seq) {
                            queue.extend(missed);
                        }
                    }
                    Err(_) => break 'run,
                },
                _ = &mut interrupt => {
                    interrupt = Box::pin(tokio::signal::ctrl_c());
                    sent = None;
                    spinner.clear();
                    if awaiting.take().is_some() {
                        eprintln!("{}", self.paint.dim("cancelled"));
                    }
                    if stopping {
                        eprintln!("  {}", self.paint.yellow("still stopping; back to the prompt (the run ends on its own)"));
                        break 'run;
                    }
                    stopping = true;
                    eprintln!("  {}", self.paint.yellow("stopping… (Ctrl-C again to return to the prompt)"));
                    let _ = self.h.stop(id);
                },
                _ = tick.tick() => {
                    if sent.as_ref().is_some_and(|sent| terminal::size().ok() != Some(sent.size)) {
                        sent = None;
                    }
                    if let Some(pending) = &awaiting {
                        let answer = match pending.poll() {
                            Ok(Some(answer)) => answer,
                            Ok(None) => continue,
                            Err(_) => Answer::No,
                        };
                        let asked = pending.0;
                        awaiting = None;
                        if matches!(answer, Answer::Stop) {
                            eprintln!("{}", self.paint.dim("cancelled"));
                            if !stopping {
                                stopping = true;
                                let _ = self.h.stop(id);
                                eprintln!("  {}", self.paint.yellow("stopping…"));
                            }
                        } else {
                            let allow = matches!(answer, Answer::Yes);
                            match self.h.approve(id, asked, allow) {
                                Ok(()) => eprintln!("{}", if allow { self.paint.green("yes") } else { self.paint.red("no") }),
                                Err(_) => eprintln!("{}", self.paint.dim("no longer pending")),
                            }
                        }
                    } else {
                        spinner.draw(&counts);
                    }
                },
            }
        }
        if awaiting.take().is_some() {
            eprintln!("{}", self.paint.dim("run ended"));
        }
        spinner.clear();
        if !stopping {
            self.fail("Session closed before a reply arrived.");
        }
    }
}

fn greeting(text: &str) -> bool {
    let words = text
        .trim()
        .trim_end_matches(['!', '.', '?', ' ', '👋'])
        .to_ascii_lowercase();
    matches!(
        words.as_str(),
        "hello"
            | "hi"
            | "hey"
            | "hello there"
            | "hi there"
            | "hey there"
            | "good morning"
            | "good afternoon"
            | "good evening"
            | "howdy"
            | "yo"
            | "hej"
    ) || text.trim() == "👋"
}

/// The commands that begin as `typed` does, by its first two characters: what an unknown command
/// may have meant.
fn close_commands(typed: &str) -> Vec<String> {
    let start: String = typed.chars().take(2).collect();
    COMMANDS
        .iter()
        .filter(|c| c.name.starts_with(&start))
        .map(|c| format!("/{}", c.name))
        .collect()
}

/// `/connect <provider> <key>`: a key typed on the line, which the history must not keep.
fn names_a_key(line: &str) -> bool {
    let mut words = line.split_whitespace();
    matches!(words.next(), Some("/connect" | "/login" | "/key"))
        && words
            .next()
            .is_some_and(|w| !w.starts_with("http://") && !w.starts_with("https://"))
        && words.next().is_some()
}

/// Takes `line` out of the history file. The file keeps what is on it when the history is next
/// written: that writes only the lines typed since.
fn forget(history: &Path, line: &str) {
    let Ok(text) = std::fs::read_to_string(history) else {
        return;
    };
    let kept: Vec<&str> = text.lines().filter(|l| l.trim() != line.trim()).collect();
    let mut body = kept.join("\n");
    if !body.is_empty() {
        body.push('\n');
    }
    let _ = std::fs::write(history, body);
}

/// The end of a session id, which is what tells sessions of the same day apart.
fn short(id: &str) -> &str {
    id.rsplit('-').next().unwrap_or(id)
}

/// `sage` or `sage chat [options] [message…]`.
pub async fn run(h: &Harness, args: &[String]) -> ExitCode {
    if !std::io::stdin().is_terminal() {
        eprintln!("error: an interactive session needs a terminal; `sage run` works without one");
        return ExitCode::from(2);
    }
    let mut rest = Vec::new();
    let mut resume: Option<String> = None;
    let mut ask = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-c" | "--continue" => resume = Some(String::new()),
            "-r" | "--resume" => match it.next() {
                Some(id) => resume = Some(id.clone()),
                None => {
                    eprintln!("error: --resume needs a session id");
                    return ExitCode::from(2);
                }
            },
            "--ask" => ask = true,
            _ => rest.push(a.clone()),
        }
    }
    let mut opts = match parse_run(&rest, false) {
        Ok(opts) => opts,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::from(2);
        }
    };
    let cwd = match sage_core::util::canonical(&opts.req.cwd) {
        Ok(dir) if dir.is_dir() => dir,
        _ => {
            eprintln!("error: no folder {}", opts.req.cwd);
            return ExitCode::from(2);
        }
    };
    let color = std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    let view: Shared = Arc::new(Mutex::new(View::default()));
    let permission_path = PathBuf::from(h.state().data_dir).join("cli-permissions.txt");
    opts.req.autonomy = chat_permission(&permission_path, ask);
    let autonomy = opts.req.autonomy.clone().unwrap_or_else(|| "auto".into());
    let first = std::mem::take(&mut opts.req.task);
    let mut chat = Chat {
        h: h.clone(),
        paint: Paint { on: color },
        color,
        view: view.clone(),
        cwd,
        session: None,
        start: opts.req,
        permission_path,
        autonomy,
        pending: Changes::default(),
        verbose: opts.verbose,
        progress: std::fs::read_to_string(
            PathBuf::from(h.state().data_dir).join("cli-progress.txt"),
        )
        .ok()
        .is_none_or(|s| s.trim() != "off"),
        choices: Vec::new(),
        quitting: false,
    };
    let history = PathBuf::from(h.state().data_dir).join("history.txt");
    let mut line_editor = editor(&view, color, history.clone());
    let repaint = line_editor.repaint_signal();
    if let Some(id) = &resume {
        chat.resume(id);
        if chat.session.is_none() {
            return ExitCode::from(2);
        }
        chat.pending.provider.clone_from(&chat.start.provider);
        chat.pending.model.clone_from(&chat.start.model);
        chat.pending.effort.clone_from(&chat.start.effort);
    }
    chat.banner();
    if !first.trim().is_empty() || chat.start.goal.is_some() {
        let first = if first.is_empty() {
            "Work towards the goal.".to_string()
        } else {
            first
        };
        if let Some(reply) = &mut view.lock().unwrap().live_reply
            && reply.placement == ReplyPlacement::InPlace
        {
            eprintln!("{}", reply.static_block());
            reply.commit();
        }
        let sent = if color {
            Some(sent_message(&first, false))
        } else {
            eprintln!("› {first}");
            None
        };
        chat.message(&first, sent).await;
    }
    let mut reuse_prompt = false;
    loop {
        chat.refresh();
        // follow() already left a blank row below the sent message. Put a
        // live reply at the spinner's cleared position, not a row below it.
        if !std::mem::take(&mut reuse_prompt)
            && view
                .lock()
                .unwrap()
                .live_reply
                .as_ref()
                .is_none_or(|reply| reply.placement != ReplyPlacement::InPlace)
        {
            eprintln!();
        }
        let prompt = Line(view.clone(), repaint.clone());
        let read = loop {
            let signal = tokio::task::block_in_place(|| line_editor.read_line(&prompt));
            match signal {
                // Reedline suspends the same input buffer. It repaints the
                // preview with the prompt, so closing it leaves no appended copy.
                Ok(Signal::HostCommand(cmd)) if chat.activity_key(&cmd) => {}
                other => break other,
            }
        };
        let (text, sent) = match read {
            Ok(Signal::Success(text)) => {
                let sending = {
                    let mut state = view.lock().unwrap();
                    if let Some(reply) = &mut state.live_reply {
                        reply.commit();
                    }
                    state.sending
                };
                let sent = sending.then(|| sent_message(&text, true));
                if names_a_key(&text) {
                    let _ = line_editor.sync_history();
                    forget(&history, &text);
                }
                (text.replace("\\\n", "\n"), sent)
            }
            Ok(Signal::CtrlC(typed)) => {
                let mut state = view.lock().unwrap();
                if let Some(reply) = &mut state.live_reply {
                    reply.commit();
                }
                drop(state);
                if typed.trim().is_empty() {
                    if chat.quitting {
                        break;
                    }
                    chat.quitting = true;
                    chat.note("Ctrl-C again (or Ctrl-D) quits");
                }
                continue;
            }
            Ok(Signal::CtrlD) => break,
            Ok(_) => continue,
            Err(e) => {
                eprintln!("error: {e}");
                break;
            }
        };
        chat.quitting = false;
        if text.trim().is_empty() {
            // Reedline has advanced one row. Reuse the empty prompt in place.
            eprint!("\x1b[1A\r\x1b[2K");
            reuse_prompt = true;
            continue;
        }
        if let Flow::Quit = chat.line(&text, sent).await {
            break;
        }
    }
    if let Some(meta) = chat.meta() {
        chat.note(&format!(
            "session {} is kept: sage --resume {} continues it",
            meta.id, meta.id
        ));
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_hints_remain_visible_while_typing_arguments() {
        let mut footer = Footer {
            view: Arc::new(Mutex::new(View::default())),
            color: false,
        };
        for (line, expected) in [
            ("/permissions ", "[auto|ask]"),
            ("/permissions a", "[auto|ask]"),
            ("/effort h", "[auto|low|high|max]"),
            ("/progress ", "[on|off]"),
        ] {
            assert!(
                footer
                    .status(line, line.len(), 80, false)
                    .contains(expected)
            );
        }
        assert!(
            !footer
                .status("//permissions ", 14, 80, false)
                .contains("[auto|ask]")
        );
    }

    #[test]
    fn chat_permissions_persist_and_ask_overrides_without_writing() {
        let path =
            std::env::temp_dir().join(format!("sage-permission-{}", sage_core::util::rand_hex(8)));
        assert_eq!(chat_permission(&path, false), None);
        for mode in ["ask", "auto"] {
            sage_core::resume::write_atomic(&path, mode.as_bytes()).unwrap();
            assert_eq!(chat_permission(&path, true).as_deref(), Some("ask"));
            let saved = chat_permission(&path, false);
            assert_eq!(saved.as_deref(), Some(mode));
            assert_eq!(resume_permission(saved.as_deref(), &[]), mode);
        }
        std::fs::write(&path, "invalid").unwrap();
        assert_eq!(chat_permission(&path, false).as_deref(), Some("ask"));
        std::fs::remove_file(path).unwrap();
    }

    fn complete(line: &str) -> Vec<String> {
        let view: Shared = Arc::new(Mutex::new(View {
            cwd: std::env::temp_dir(),
            providers: vec![
                ("deepseek".into(), "DeepSeek".into()),
                ("openrouter".into(), "OpenRouter".into()),
            ],
            models: vec!["deepseek-flash".into(), "deepseek-v4-pro".into()],
            ..Default::default()
        }));
        Complete { view }
            .complete(line, line.len())
            .suggestions()
            .iter()
            .map(|s| s.value.clone())
            .collect()
    }

    #[test]
    #[ignore = "synthetic timing probe"]
    fn activity_page_timing_probe() {
        let events: Vec<_> = (0..160)
            .map(|seq| Event {
                seq,
                ts: seq,
                kind: EventKind::Note {
                    turn: 1,
                    kind: "fixture".into(),
                    text: format!(
                        "{seq:03}: {}",
                        "Measured example work and a separate test result. ".repeat(18)
                    ),
                },
            })
            .collect();
        let mut reply = LiveReply {
            events,
            question: None,
            open: true,
            page: 0,
            placement: ReplyPlacement::Committed,
            verbose: false,
            color: false,
            cache: None,
            detail_cache: activity::DetailCache::default(),
            answer_cache: activity::AnswerCache::default(),
        };
        std::hint::black_box(reply.prompt(80, 31));
        let start = Instant::now();
        for page in 1..=35 {
            reply.page = page;
            std::hint::black_box(reply.prompt(80, 31));
        }
        println!(
            "35 page changes: {:.3}ms",
            start.elapsed().as_secs_f64() * 1000.0
        );
    }

    #[test]
    #[ignore = "synthetic timing probe"]
    fn inline_reply_timing_probe() {
        let mut events: Vec<_> = (0..1000)
            .map(|seq| Event {
                seq,
                ts: seq,
                kind: EventKind::Note {
                    turn: 1,
                    kind: "fixture".into(),
                    text: format!("{seq:03}: An example observation to fill the activity panel."),
                },
            })
            .collect();
        events.push(Event {
            seq: 1000,
            ts: 1000,
            kind: EventKind::Finish {
                status: FinishStatus::Done,
                summary: "Detailed **structured** answer with `source` and _emphasis_.\n"
                    .repeat(100),
                verified: true,
                evidence: String::new(),
            },
        });
        let mut reply = LiveReply {
            events,
            question: None,
            open: true,
            page: 0,
            placement: ReplyPlacement::InPlace,
            verbose: false,
            color: true,
            cache: None,
            detail_cache: activity::DetailCache::default(),
            answer_cache: activity::AnswerCache::default(),
        };
        let initial = reply.prompt(90, 130);
        assert!(initial.contains("structured") && initial.contains("PgUp/PgDn"));
        let start = Instant::now();
        for page in 1..=500 {
            reply.page = page % 70;
            std::hint::black_box(reply.prompt(90, 130));
        }
        println!(
            "500 inline page changes: {:.3}ms",
            start.elapsed().as_secs_f64() * 1000.0
        );
    }

    #[test]
    fn a_slash_lists_the_commands_and_an_argument_lists_its_values() {
        assert_eq!(complete("/").len(), COMMANDS.len());
        assert_eq!(complete("/pro"), ["/provider", "/progress"]);
        assert_eq!(complete("/prov"), ["/provider"]);
        assert_eq!(complete("/prog"), ["/progress"]);
        assert_eq!(complete("/progress o"), ["on", "off"]);
        assert_eq!(
            complete("/mode"),
            ["/model"],
            "/mode is for developers, not offered"
        );
        assert_eq!(complete("/provider o"), ["openrouter"]);
        assert_eq!(complete("/model deepseek-v"), ["deepseek-v4-pro"]);
        assert_eq!(complete("/effort m"), ["max"]);
        assert!(
            complete("fix src/main.rs").is_empty(),
            "a slash inside a message is not a command"
        );
    }

    #[test]
    fn slash_completion_replaces_the_whole_token_but_keeps_later_arguments() {
        let mut complete = Complete {
            view: Arc::new(Mutex::new(View::default())),
        };
        let line = "/permi ask";
        let result = complete.complete(line, 4);
        let command = &result.suggestions()[0];
        assert_eq!(command.value, "/permissions");
        assert_eq!(&line[command.span.start..command.span.end], "/permi");
        assert_eq!(&line[command.span.end..], " ask");
        assert!(!command.append_whitespace);

        let line = "/permissions assk";
        let result = complete.complete(line, "/permissions as".len());
        let arg = &result.suggestions()[0];
        assert_eq!(arg.value, "ask");
        assert_eq!(&line[arg.span.start..arg.span.end], "assk");

        let result = complete.complete("/permi", 6);
        assert!(result.suggestions()[0].append_whitespace);
    }

    #[test]
    fn disk_pickers_load_on_demand_and_refresh_when_reopened() {
        let cwd = std::env::temp_dir().join(format!("sage-picker-{}", std::process::id()));
        let skills = cwd.join(".sage/skills");
        std::fs::create_dir_all(&skills).unwrap();
        let view = Arc::new(Mutex::new(View {
            cwd: cwd.clone(),
            disk_menu: Some(DiskMenu {
                h: Harness::at(cwd.join("state")),
                rows: None,
            }),
            ..Default::default()
        }));
        let mut complete = Complete { view: view.clone() };
        let mut values = |line: &str| {
            complete
                .complete(line, line.len())
                .suggestions()
                .iter()
                .map(|s| s.value.clone())
                .collect::<Vec<_>>()
        };

        assert!(values("hello").is_empty());
        assert!(
            view.lock()
                .unwrap()
                .disk_menu
                .as_ref()
                .unwrap()
                .rows
                .is_none()
        );
        std::fs::write(skills.join("fixture-one.md"), "First skill").unwrap();
        assert_eq!(values("/skills fixture"), ["fixture-one"]);
        // While the same picker is open, typing a longer prefix filters its snapshot.
        std::fs::write(skills.join("fixture-two.md"), "Second skill").unwrap();
        assert!(values("/skills fixture-t").is_empty());
        let _ = values("/");
        assert_eq!(values("/skills fixture-t"), ["fixture-two"]);
        assert!(values("/resume ").is_empty());
        assert!(values("/skills fixture-t").contains(&"fixture-two".to_string()));
        std::fs::remove_dir_all(cwd).unwrap();
    }

    #[test]
    fn enter_runs_a_picked_command_and_only_takes_a_picked_file() {
        let runs_pick = |line: &str| matches!(enter_for(line), ReedlineEvent::Multiple(events) if matches!(events[0], ReedlineEvent::Enter));
        let runs_typed = |line: &str| matches!(enter_for(line), ReedlineEvent::Multiple(events) if matches!(events[0], ReedlineEvent::Esc));
        assert!(runs_pick("/sta"));
        assert!(runs_pick("/provider open"));
        assert!(runs_typed("/connect "));
        assert!(matches!(enter_for("look at @src/ma"), ReedlineEvent::Enter));
        assert!(matches!(
            enter_for("/goal read @src/ma"),
            ReedlineEvent::Enter
        ));
        assert!(matches!(enter_for("fix the tests"), ReedlineEvent::Enter));
    }

    #[test]
    fn paste_creates_a_single_insert_without_submitting_or_erasing_on_empty() {
        assert!(matches!(paste_into_draft(""), ReedlineEvent::None));
        assert!(matches!(paste_into_draft("\x1b"), ReedlineEvent::None));
        let paste = paste_into_draft("/permissions auto\r\n日本語 👩‍💻\rnext\trow\0");
        assert!(matches!(paste, ReedlineEvent::Multiple(events)
                if matches!(events.as_slice(), [ReedlineEvent::Edit(commands), ReedlineEvent::Esc]
                    if matches!(commands.as_slice(), [EditCommand::InsertString(content)]
                        if content == "/permissions auto\n日本語 👩‍💻\nnext\trow"))));
        assert!(
            matches!(enter_for("/permissions auto\n"), ReedlineEvent::Multiple(events)
                if matches!(events.as_slice(), [ReedlineEvent::Esc, ReedlineEvent::Submit]))
        );
    }

    #[test]
    fn non_ascii_whitespace_delimits_attachment_completions() {
        let view = Arc::new(Mutex::new(View {
            cwd: PathBuf::from(env!("CARGO_MANIFEST_DIR")),
            ..Default::default()
        }));
        let mut complete = Complete { view };
        let line = "see\u{2003}@Cargo.t";
        let results = complete.complete(line, line.len());
        let selected = &results.suggestions()[0];
        assert_eq!(selected.value, "@Cargo.toml");
        assert_eq!(&line[selected.span.start..selected.span.end], "@Cargo.t");
        assert!(complete.complete("é", 1).suggestions().is_empty());
    }

    #[test]
    fn short_activity_keeps_the_answer_inline_on_resize_and_close() {
        let events = vec![Event {
            seq: 1,
            ts: 1,
            kind: EventKind::Finish {
                status: FinishStatus::Done,
                summary: "The two markers are north and south.".into(),
                verified: true,
                evidence: String::new(),
            },
        }];
        let mut reply = LiveReply {
            events,
            question: None,
            open: true,
            page: 0,
            placement: ReplyPlacement::InPlace,
            verbose: false,
            color: true,
            cache: None,
            detail_cache: activity::DetailCache::default(),
            answer_cache: activity::AnswerCache::default(),
        };
        let wide = reply.prompt(96, 28);
        let shape = reply.resize_anchor(48, 16).unwrap();
        assert_eq!(
            shape,
            "\r\n".repeat(
                wide.lines()
                    .map(|line| markdown::clean(line).width().max(1).div_ceil(48))
                    .sum::<usize>(),
            )
        );
        assert!(reply.resize_anchor(48, 16).is_none());
        let narrow = reply.prompt(48, 16);
        assert!(narrow.contains('╭') && narrow.contains('╯'));
        assert!(narrow.contains("to close") && narrow.contains("north and south"));
        reply.close();
        let closed = reply.prompt(48, 16);
        assert!(closed.contains("to open") && closed.contains("north and south"));
        assert!(!closed.contains('╭'));
        // Even when only one detail row fits, the reply remains in the same viewport.
        reply.open = true;
        let tiny = reply.prompt(32, 10);
        assert!(tiny.contains("north") && tiny.contains("south.") && tiny.contains("Activity"));
        assert!(!tiny.contains("Latest Activity"));
    }

    #[test]
    fn sent_question_has_two_full_line_fills_and_rewraps_text_by_cells() {
        let text = "This is a user query deliberately wide enough to wrap on a narrow phone-sized terminal: please list both markers.";
        let wide = sent_rows(text, 96);
        let narrow = sent_rows(text, 48);
        assert!(narrow.len() > wide.len());
        for rows in [wide, narrow] {
            assert_eq!(rows.first().unwrap(), GRAY_ROW);
            assert_eq!(rows.last().unwrap(), GRAY_ROW);
            assert!(rows.iter().all(|row| row.starts_with(GRAY_ROW)));
            assert_eq!(rows.iter().filter(|row| row.contains('›')).count(), 1);
            let words = rows
                .iter()
                .flat_map(|row| {
                    let clean = markdown::clean(row);
                    clean
                        .split_whitespace()
                        .filter(|word| *word != "›")
                        .map(str::to_owned)
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>();
            assert_eq!(words.join(" "), text);
        }
    }

    #[test]
    fn narrow_footer_preserves_permissions_before_long_model_and_folder() {
        let cwd = PathBuf::from("a-long-parent/a-long-child/project");
        for mode in ["ask", "auto"] {
            let parts = vec![
                "一個非常に長いモデル名 via text".to_owned(),
                "effort auto".to_owned(),
                format!("permissions {mode}"),
                tilde(&cwd),
                "session 0000".to_owned(),
            ];
            let status = footer_text(&parts, &cwd, 44);
            assert!(status.starts_with(&format!("permissions {mode}")));
            assert!(status.width() <= 44);
            assert_eq!(footer_text(&parts, &cwd, 7), mode);
        }
    }

    #[test]
    fn footer_does_not_wrap_narrow_terminal() {
        use unicode_width::UnicodeWidthStr;

        let mut footer = Footer {
            view: Arc::new(Mutex::new(View {
                footer: vec!["漢字漢字・développeur・a long project name and model".into()],
                ..Default::default()
            })),
            color: false,
        };
        for cols in [0, 1, 7, 8, 12, 19, 20, 80] {
            for input in ["/", "draft"] {
                let rendered = footer.status(input, input.len(), cols, false);
                assert!(rendered.lines().all(|row| row.width() < usize::from(cols)));
            }
        }
    }

    #[test]
    fn completed_filename_with_spaces_is_attached() {
        let cwd =
            std::env::temp_dir().join(format!("sage-attachment-spaces-{}", std::process::id()));
        std::fs::create_dir_all(&cwd).unwrap();
        let wanted = cwd.join("project notes.txt");
        std::fs::write(&wanted, "benign fixture").unwrap();
        let view = Arc::new(Mutex::new(View {
            cwd: cwd.clone(),
            ..Default::default()
        }));
        let line = "read @proj";
        let result = Complete { view }.complete(line, line.len());
        let candidate = &result.suggestions()[0].value;
        let files = attachments(&format!("read {candidate}"), &cwd);
        std::fs::remove_dir_all(&cwd).unwrap();
        assert_eq!(files, [wanted.to_string_lossy().into_owned()]);
    }

    #[test]
    fn quoted_attachment_paths_round_trip_through_nested_completion() {
        let cwd =
            std::env::temp_dir().join(format!("sage-attachment-quoted-{}", std::process::id()));
        let folder = cwd.join("team notes");
        let target = folder.join("release!.txt");
        let punctuation = cwd.join("ready!");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(&target, "fixture").unwrap();
        std::fs::write(&punctuation, "fixture").unwrap();
        let mut complete = Complete {
            view: Arc::new(Mutex::new(View {
                cwd: cwd.clone(),
                ..Default::default()
            })),
        };
        let request = "read @te";
        let initial = complete.complete(request, request.len());
        let next = format!("read {}re", initial.suggestions()[0].value);
        let nested = complete.complete(&next, next.len());
        let file = &nested.suggestions()[0].value;
        assert_eq!(file, "@\"team notes/release!.txt\"");
        let found = attachments(&format!("read {file}, or @\"ready!\""), &cwd);
        assert!(attachments("read @\"team notes/release!.txt", &cwd).is_empty());
        assert!(matches!(
            enter_for("/goal read @\"team notes/re"),
            ReedlineEvent::Enter
        ));
        std::fs::remove_dir_all(&cwd).unwrap();
        assert_eq!(
            found.iter().map(Path::new).collect::<Vec<_>>(),
            [target.as_path(), punctuation.as_path()]
        );
    }

    #[test]
    fn at_words_name_files_to_attach() {
        let dir = std::env::temp_dir().join(format!("sage-chat-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/main.rs"), "fn main() {}").unwrap();
        let files = attachments("look at @src/main.rs, and @nope.rs", &dir);
        assert_eq!(
            files,
            [dir.join("src/main.rs").to_string_lossy().into_owned()]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_key_typed_on_the_line_is_taken_out_of_the_history() {
        assert!(names_a_key("/connect openrouter sk-or-123"));
        assert!(!names_a_key("/connect openrouter"));
        assert!(!names_a_key("/connect http://localhost:11434/v1 qwen3"));
        assert!(!names_a_key("connect openrouter sk"));
        let file = std::env::temp_dir().join(format!("sage-history-{}", std::process::id()));
        std::fs::write(
            &file,
            "fix the tests\n/connect openrouter sk-or-123\n/status\n",
        )
        .unwrap();
        forget(&file, "/connect openrouter sk-or-123");
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "fix the tests\n/status\n"
        );
        std::fs::remove_file(&file).unwrap();
    }

    #[test]
    fn an_unknown_command_is_matched_by_characters_not_bytes() {
        assert!(close_commands("st").contains(&"/status".to_string()));
        assert!(close_commands("→").is_empty());
        assert!(close_commands("日本語で説明して").is_empty());
        assert!(close_commands("é").is_empty());
        assert_eq!(close_commands("").len(), COMMANDS.len());
    }

    #[test]
    fn greetings_do_not_swallow_tasks() {
        for line in ["Hello!", "HI there 👋", "hey...", "Hej!"] {
            assert!(greeting(line));
        }
        for line in [
            "Hello! Read the docs",
            "Hi @note.txt",
            "hello.rs",
            "hello world",
            "",
        ] {
            assert!(!greeting(line));
        }
    }

    #[test]
    fn ids_and_paths_read_short() {
        assert_eq!(short("20261120-134903-2ebc"), "2ebc");
        assert_eq!(tilde(&sage_core::util::home_dir()), "~");
    }
}
