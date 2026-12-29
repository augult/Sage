//! `sage` in a terminal: a conversation with `/` commands.
//!
//! A line editor reads a message or a command. A message goes to the current session, or opens
//! one, and its run is followed here until it ends: Ctrl-C stops it, an approval is one key, and
//! a question the model asks is answered with the next message (a number picks a choice).

mod activity;
mod approval;
mod code;
mod command_card;
mod frame;
mod hint_keys;
mod listing;
mod markdown;
mod palette;
mod panel;
mod picker;
mod private_history;
mod run_editor;
mod session_picker;
mod theme;
mod timeline;
#[cfg(windows)]
mod windows_clipboard;

use super::{Paint, Printer, parse_run};
use crossterm::clipboard::CopyToClipboard;
use crossterm::cursor::SetCursorStyle;
use crossterm::event::{self as term, Event as TermEvent, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::{execute, terminal};
use nu_ansi_term::{Color, Style};
use reedline::{
    Completer, CompletionResult, CursorConfig, EditCommand, EditMode, Emacs, ExampleHighlighter,
    FileBackedHistory, Highlighter, Hinter, History, IdeMenu, InputMode, MenuBuilder, Prompt,
    PromptEditMode, PromptHistorySearch, PromptHistorySearchStatus, Reedline, ReedlineEvent,
    ReedlineMenu, ReedlineRawEvent, Signal, Span, StatusLine, StyledText, Suggestion,
    ValidationResult, Validator, default_emacs_keybindings,
};
use run_editor::{Controls, FollowUps, Outcome, Queued, Running};
use sage_core::events::{Event, EventKind, FinishStatus};
use sage_core::harness::{Changes, Ending, Harness, SessionMeta, SessionStatus, StartRequest};
use sage_core::util::one_line;
use std::borrow::Cow;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex, atomic::AtomicBool};

use unicode_width::UnicodeWidthStr;

/// Sage green, from the 256-colour palette.
const ACCENT: u8 = 108;
const MENU: &str = "complete";
const MENU_ROWS: u16 = 5;

struct Command {
    name: &'static str,
    args: &'static str,
    about: &'static str,
}

impl Command {
    /// What the command list says beside the name.
    fn note(&self) -> String {
        if self.args.is_empty() {
            self.about.to_owned()
        } else {
            format!("{}  {}", self.args, self.about)
        }
    }
}

const COMMANDS: &[Command] = &[
    Command {
        name: "help",
        args: "",
        about: "list commands and keys",
    },
    Command {
        name: "new",
        args: "",
        about: "start a new session",
    },
    Command {
        name: "clear",
        args: "",
        about: "clear the screen and start over",
    },
    Command {
        name: "sessions",
        args: "",
        about: "browse sessions",
    },
    Command {
        name: "resume",
        args: "<id>",
        about: "reopen a session",
    },
    Command {
        name: "rename",
        args: "<title>",
        about: "rename this session",
    },
    Command {
        name: "connect",
        args: "<provider|url>",
        about: "add a provider or its API key",
    },
    Command {
        name: "provider",
        args: "[id]",
        about: "switch provider",
    },
    Command {
        name: "model",
        args: "[name]",
        about: "switch model",
    },
    Command {
        name: "effort",
        args: "[auto|low|high|max]",
        about: "set how hard it thinks",
    },
    Command {
        name: "update",
        args: "[install|cancel]",
        about: "check for updates",
    },
    Command {
        name: "permissions",
        args: "[auto|ask]",
        about: "act freely or ask first",
    },
    Command {
        name: "skills",
        args: "[name]",
        about: "list skills or turn one on",
    },
    Command {
        name: "goal",
        args: "[condition|clear]",
        about: "work until a goal is met",
    },
    Command {
        name: "init",
        args: "",
        about: "write an AGENTS.md for this project",
    },
    Command {
        name: "cd",
        args: "<dir>",
        about: "change folder",
    },
    Command {
        name: "diff",
        args: "",
        about: "show changed files",
    },
    Command {
        name: "status",
        args: "",
        about: "show model, folder and session",
    },
    Command {
        name: "stats",
        args: "",
        about: "show or hide the stats panel",
    },
    Command {
        name: "cost",
        args: "",
        about: "show tokens, cost and time",
    },
    Command {
        name: "reply",
        args: "[number]",
        about: "show an answer again",
    },
    Command {
        name: "copy",
        args: "[number]",
        about: "copy a message you sent",
    },
    Command {
        name: "tools",
        args: "[compact|full]",
        about: "show less or more tool detail",
    },
    Command {
        name: "thinking",
        args: "[on|off]",
        about: "show or hide the model's thinking",
    },
    Command {
        name: "progress",
        args: "[on|off]",
        about: "show updates while Sage works",
    },
    Command {
        name: "verbose",
        args: "",
        about: "show thinking and all tool output",
    },
    Command {
        name: "exit",
        args: "",
        about: "quit",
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
    draft: String,
    timeline: timeline::Timeline,
    running: Option<Running>,
    /// The messages and commands that wait for the run to end.
    queue: Vec<String>,
    queue_paused: bool,
    /// Ctrl+C was pressed at an empty prompt.
    quitting: bool,
    /// The panel was asked for in a window too narrow for it.
    narrow: bool,
    panel: panel::Panel,
    footer: Vec<String>,
    /// On the start screen: the session this folder was left with.
    last: Option<String>,
    providers: Vec<(String, String)>,
    models: Vec<String>,
    disk_menu: Option<DiskMenu>,
    /// Every file under a folder, for the names typed after `@`.
    files: Option<(PathBuf, Vec<String>)>,
    /// Where the list of completions goes.
    place: palette::Place,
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

impl View {
    fn no_provider(&self) -> bool {
        self.footer
            .first()
            .is_some_and(|part| part.starts_with(NO_PROVIDER))
    }
}

/// How the header and the status line begin where no provider has a key.
const NO_PROVIDER: &str = "no key yet";

type Shared = Arc<Mutex<View>>;

enum Flow {
    Go,
    Quit,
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

// A PTY can report zero before its host has set a window size.
fn terminal_dimensions() -> (u16, u16) {
    terminal::size()
        .ok()
        .filter(|&(w, h)| w != 0 && h != 0)
        .unwrap_or((80, 24))
}

fn width() -> usize {
    usize::from(terminal_dimensions().0).max(20)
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

/// Whether the cursor is at the end of a file's name being typed.
fn typing_file(before: &str) -> bool {
    attachment_tokens(before)
        .last()
        .is_some_and(|token| token.end == before.len() && (!token.quoted || !token.closed))
}

/// What became of the attachment tokens in a message, for the rows under it.
fn attachment_notes(text: &str, cwd: &Path, p: &Paint) -> Vec<String> {
    let mut attached = Vec::new();
    let mut problems = Vec::new();
    for token in attachment_tokens(text).filter(|token| token.closed) {
        let name = if token.quoted {
            &token.path
        } else {
            token.path.trim_end_matches(ATTACHMENT_PUNCTUATION)
        };
        let path = expand(cwd, name);
        let shown = listing::inline(name);
        if path.is_file() {
            attached.push(shown);
        } else if name.is_empty() {
        } else if path.is_dir() {
            problems.push(format!("{shown} is a folder, so it was not attached"));
        } else if token.quoted || Path::new(name).extension().is_some() {
            // `@someone` and `@types/node` are no misspelled files.
            problems.push(format!("{shown} was not found, so it was not attached"));
        }
    }
    let mut rows = Vec::new();
    if !attached.is_empty() {
        let text = format!("attached {}", attached.join(", "));
        rows.push(format!("  {}", theme::tint(p, theme::DIM, &text)));
    }
    rows.extend(
        problems
            .iter()
            .map(|text| theme::tint(p, theme::AMBER, &format!("! {text}"))),
    );
    rows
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
    use FinishStatus::{Done, Yielded};
    match (m.status, m.outcome, m.ending) {
        (SessionStatus::Running, ..) => "running",
        (_, Some(Done | Yielded), Ending::CheckFailing) => "check failing",
        (_, Some(Done | Yielded), Ending::Asked) => "asked you",
        (_, Some(Done | Yielded), Ending::Checked) => "✓ checked",
        (_, Some(Done), _) => "done",
        (_, Some(Yielded), _) => "answered",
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
        let (dir, stem) = match typed.rfind(std::path::is_separator) {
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
                let matches = name.starts_with(stem)
                    || (cfg!(windows)
                        && name
                            .get(..stem.len())
                            .is_some_and(|p| p.eq_ignore_ascii_case(stem)));
                if !matches || (!stem.starts_with('.') && name.starts_with('.')) {
                    return None;
                }
                let is_dir = e.file_type().ok()?.is_dir();
                (is_dir || !dirs_only).then_some((is_dir, name))
            })
            .collect();
        found.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        let mut nested = Vec::new();
        if prefix == "@" && dir.is_empty() && !stem.is_empty() && !stem.starts_with('.') {
            nested = self.nested_files(&cwd, stem, 40usize.saturating_sub(found.len()));
        }
        let near: Vec<_> = found
            .into_iter()
            .take(40)
            .map(|(is_dir, name)| {
                let slash = if !is_dir {
                    ""
                } else if cfg!(windows) && dir.ends_with('\\') {
                    "\\"
                } else {
                    "/"
                };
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
                (value, path, is_dir)
            })
            .collect();
        near.into_iter()
            .chain(
                nested
                    .into_iter()
                    .map(|path| (quoted_path(&path, quoted), path, false)),
            )
            .map(|(value, path, is_dir)| Suggestion {
                // The list shows names as they are, without the marks they need here.
                display_override: (prefix == "@").then_some(path),
                ..suggestion(value, String::new(), Span::new(start, end), !is_dir)
            })
            .collect()
    }

    /// Files further down whose names begin with `stem`, then those that contain it.
    fn nested_files(&self, cwd: &Path, stem: &str, most: usize) -> Vec<String> {
        let mut view = self.view.lock().unwrap();
        if view.files.as_ref().is_none_or(|(root, _)| root != cwd) {
            let budget = std::time::Duration::from_millis(150);
            let files = sage_core::workspace::files_under(cwd, 20_000, budget);
            view.files = Some((cwd.to_owned(), files));
        }
        let stem = stem.to_lowercase();
        let files = view.files.iter().flat_map(|(_, files)| files);
        let mut found: Vec<(bool, &String)> = files
            .filter_map(|path| {
                let (_, name) = path.rsplit_once('/')?;
                let name = name.to_lowercase();
                name.contains(&stem)
                    .then(|| (!name.starts_with(&stem), path))
            })
            .collect();
        found.sort();
        found
            .into_iter()
            .take(most)
            .map(|(_, path)| path.clone())
            .collect()
    }
}

/// `@path`, in quotes where the path would not end by itself.
fn quoted_path(path: &str, quoted: bool) -> String {
    if quoted
        || path.contains(char::is_whitespace)
        || path.contains('"')
        || path.ends_with(ATTACHMENT_PUNCTUATION)
    {
        let escaped = path.replace('\\', "\\\\").replace('"', "\\\"");
        format!("@\"{escaped}\"")
    } else {
        format!("@{path}")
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
                    suggestion(
                        format!("/{}", c.name),
                        c.note(),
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
            "tools" => fixed(&[
                ("compact", "click to open tool lists and results"),
                ("full", "show all tool lists and results automatically"),
            ]),
            "thinking" => fixed(&[
                ("on", "every answer shows its thinking, to open"),
                ("off", "leave the thinking out"),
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

/// What the user sent: bold, behind a sage bar.
fn sent_rows(text: &str, columns: usize, paint: &Paint) -> Vec<String> {
    let indent = theme::indent(columns);
    let bar = theme::tint(paint, theme::SAGE, "▎");
    markdown::literal(text, theme::grid(columns).saturating_sub(2).max(1))
        .iter()
        .map(|row| format!("{indent}{bar} {}", paint.bold(row)))
        .collect()
}

/// Where the input breaks into rows of whole words. A break takes the place of the space at the
/// byte offset it names, so that the text drawn stays as long as the text typed and the cursor
/// stays right. Also returns the rows the text takes. A word longer than a row is left to the
/// terminal, which cuts it at its edge.
fn wrap_input(text: &str, columns: usize) -> (Vec<usize>, usize) {
    use unicode_segmentation::UnicodeSegmentation;
    let columns = columns.max(1);
    let begin = theme::margin(columns) + 2;
    let end = (begin + theme::grid(columns).saturating_sub(2).max(1))
        .min(columns.saturating_sub(1))
        .max(begin + 1);
    let mut breaks = Vec::new();
    let mut rows = 1;
    let mut x = begin;
    // The last space of this row, and the column after it.
    let mut space: Option<(usize, usize)> = None;
    for (at, g) in text.grapheme_indices(true) {
        if g.contains('\n') {
            (x, space) = (begin, None);
            rows += 1;
            continue;
        }
        let width = g.width();
        if x + width > end {
            if g == " " {
                breaks.push(at);
                (x, space) = (begin, None);
                rows += 1;
                continue;
            }
            if let Some((from, after)) = space.take() {
                breaks.push(from);
                x = begin + x - after;
                rows += 1;
            } else if x + width > columns {
                x = 0;
                rows += 1;
            }
        }
        x += width;
        if g == " " {
            space = Some((at, x));
        }
    }
    // The cursor after a row that is full to its edge stands on the next one.
    (breaks, rows + usize::from(x >= columns))
}

struct ActivityData {
    events: Vec<Event>,
    reply: usize,
    total: usize,
}

struct Line(Shared, bool);

impl Line {
    fn render_at(&self, size: (u16, u16)) -> String {
        let (block, side) = self.parts(size);
        let Some(side) = side else {
            return block;
        };
        let mut rows: Vec<String> = block.lines().map(str::to_owned).collect();
        side.beside(&mut rows);
        rows.iter().flat_map(|row| [row, "\r\n"]).collect()
    }

    /// The conversation, and the panel that stands beside it.
    fn parts(&self, (w, h): (u16, u16)) -> (String, Option<panel::Side>) {
        let mut view = self.0.lock().unwrap();
        let (columns, rows) = (usize::from(w).max(1), usize::from(h));
        let paint = Paint { on: self.1 };
        // The panel takes its columns from the conversation. The input and
        // the status line go on under both.
        let main = panel::cells(columns, rows)
            .filter(|_| view.panel.on)
            .map(|cells| columns - cells);
        let screen = columns;
        let columns = main.unwrap_or(screen);
        // Keep the entire input and status line inside the viewport. The
        // highlighter sees the actual draft first.
        let (_, input) = wrap_input(&view.draft, screen);
        // The most a list of completions takes, with the status line over it.
        let listing = view.draft.starts_with('/') || view.draft.contains('@');
        let most = palette::most_rows(rows);
        // The list never moves the conversation, but it may cover the end of
        // it. A request waiting for approval must stay in view, and without
        // escape codes nothing can be drawn over: then the list takes its rows.
        let asking = view.running.as_ref().is_some_and(|r| r.approval.is_some());
        let covers = self.1 && !asking;
        let menu = if listing && !covers { most } else { 0 };
        // One blank row sets the input apart from the conversation above it,
        // whether or not the command list is open.
        let spacer = rows >= 20 && !view.timeline.is_empty();
        let room = rows.saturating_sub(input + 3 + menu + usize::from(spacer));
        // What waits to be sent stands right above the input. A request that needs an answer
        // comes first where rows are short.
        let waiting = if asking {
            room.saturating_sub(12)
        } else {
            room / 4
        };
        let queue = run_editor::queue_rows(
            &view.queue,
            view.queue_paused,
            columns,
            waiting.max(usize::from(room >= 3)),
            &paint,
        );
        let room = room.saturating_sub(queue.len());
        let mut run = view
            .running
            .as_mut()
            .map(|run| run.draw(columns, room, &paint))
            .unwrap_or_default();
        // What the run says belongs to the conversation, the queue to the input.
        let said = run.below.len();
        if !queue.is_empty() {
            if !run.below.is_empty() && spacer {
                run.below.push(String::new());
            }
            run.below.extend(queue);
        }
        let folder = tilde(&view.cwd);
        let header = timeline::header(
            env!("CARGO_PKG_VERSION"),
            view.footer.first().map(String::as_str),
            &folder,
            columns,
            &paint,
        );
        let mut block = view.timeline.render(
            &header,
            columns,
            room.saturating_sub(run.below.len()),
            &paint,
            run.phase.as_deref(),
            spacer && run.below.is_empty(),
        );
        if main.is_some() {
            // The panel is as high as the screen, so the input stays at the bottom.
            let blank = room
                .saturating_sub(run.below.len())
                .saturating_sub(block.matches('\n').count());
            let blank = vec![String::new(); blank];
            run.below.splice(said..said, blank);
        }
        for line in run.below {
            block.push_str(&line);
            block.push_str("\r\n");
        }
        // Under the input where the list always fits, else over the conversation.
        let end = block.matches('\n').count();
        if spacer {
            block.push_str("\r\n");
        }
        let live = view.running.as_ref().map(Running::live);
        let height = end + usize::from(spacer);
        let side = view.panel.draw(main, height, screen, live, &paint);
        let used = end + usize::from(spacer) + input;
        view.place.put(
            (listing && covers && used + most >= rows).then_some(end),
            main,
        );
        (block, side)
    }
}
impl Prompt for Line {
    fn render_prompt_left(&self) -> Cow<'_, str> {
        Cow::Owned(self.render_at(terminal_dimensions()))
    }
    fn render_prompt_right(&self) -> Cow<'_, str> {
        Cow::Borrowed("")
    }
    fn render_prompt_indicator(&self, _mode: PromptEditMode) -> Cow<'_, str> {
        Cow::Owned(prompt_mark(usize::from(terminal_dimensions().0), self.1))
    }
    fn render_prompt_multiline_indicator(&self) -> Cow<'_, str> {
        let columns = usize::from(terminal_dimensions().0);
        Cow::Owned(format!("{}  ", theme::indent(columns)))
    }
    fn render_prompt_history_search_indicator(&self, search: PromptHistorySearch) -> Cow<'_, str> {
        let failing = match search.status {
            PromptHistorySearchStatus::Passing => "",
            PromptHistorySearchStatus::Failing => "no match: ",
        };
        let indent = theme::indent(usize::from(terminal_dimensions().0));
        Cow::Owned(format!("{indent}({failing}search {}) ", search.term))
    }
    fn get_prompt_color(&self) -> Color {
        // Reedline paints the whole viewport as its left prompt, even if it
        // starts midway through an unstyled answer. Its green prompt default
        // would leak into that text until the next styled row.
        Color::Default
    }
    fn get_indicator_color(&self) -> Color {
        theme::SAGE.color()
    }
}

/// The mark the input starts with.
fn prompt_mark(columns: usize, color: bool) -> String {
    let indent = theme::indent(columns);
    if color {
        format!("{indent}\x1b[1m❯\x1b[22m ")
    } else {
        format!("{indent}❯ ")
    }
}

/// Shown in the empty input. It is never part of the line.
struct Placeholder(bool, Shared);

impl Hinter for Placeholder {
    fn handle(
        &mut self,
        line: &str,
        _pos: usize,
        _history: &dyn History,
        use_ansi_coloring: bool,
        _cwd: &str,
    ) -> String {
        if !line.is_empty() || !self.0 || !use_ansi_coloring {
            return String::new();
        }
        let columns = usize::from(terminal_dimensions().0);
        let room = columns.saturating_sub(theme::margin(columns) + 3);
        let text = {
            let view = self.1.lock().unwrap();
            if view.running.is_some() {
                "Type to queue a message"
            } else if view.no_provider() {
                "Type /connect to add a provider"
            } else {
                "Ask anything, or / for commands"
            }
        };
        let text = theme::fit(text, room);
        theme::tint(&Paint { on: true }, theme::DIM, &text)
    }
    fn complete_hint(&self) -> String {
        String::new()
    }
    fn next_hint_token(&self) -> String {
        String::new()
    }
}

/// Under the line being typed: how the checks stand, and where the next message goes.
struct Footer {
    view: Shared,
    color: bool,
}

impl StatusLine for Footer {
    fn status(&mut self, line: &str, pos: usize, columns: u16, ansi: bool) -> String {
        let columns = usize::from(columns);
        if columns < 8 {
            return String::new();
        }
        let (open, over) = {
            let place = &self.view.lock().unwrap().place;
            (place.open, place.over())
        };
        let command = palette::is_command_draft(line);
        let file = typing_file(&line[..line.floor_char_boundary(pos.min(line.len()))]);
        // Under the input, the lists of commands and files draw their own keys.
        if open && !over && (command || file) {
            return String::new();
        }
        let color = self.color && ansi;
        let p = Paint { on: self.color };
        let indent = theme::indent(columns);
        // Over the conversation, the status line keeps its row.
        let above = if over { "\n" } else { "" };
        if open && file {
            let keys = hint_keys::fit(palette::FILE_KEYS, columns - 1 - indent.len(), color);
            return format!("{above}{indent}{keys}");
        }
        // Argument completion keeps its existing footer.
        if line.starts_with('/') && !line.starts_with("//") && (open || !command) {
            if let Some((name, _)) = line[1..].split_once(' ')
                && let Some(cmd) = COMMANDS
                    .iter()
                    .find(|c| c.name == name && !c.args.is_empty())
            {
                let hint = format!("  {}  {}", cmd.args, cmd.about);
                let hint = markdown::clip(&hint, columns - 1 - indent.len());
                return format!("{above}{indent}{}", theme::tint(&p, theme::DIM, hint));
            }
            let keys = hint_keys::fit(palette::KEYS, columns - 1 - indent.len(), color);
            return format!("{above}{indent}{keys}");
        }
        let available = theme::grid(columns);
        let view = self.view.lock().unwrap();
        // A line of state with the key that changes it. The key alone goes first.
        let with_key = |text: &str, key: (&str, &str)| {
            let room = available.saturating_sub(text.width() + 3);
            let keys = hint_keys::fit(&[key], room, color);
            let text = theme::tint(&p, theme::MUTED, markdown::clip(text, available));
            let gap = if keys.is_empty() { "" } else { "   " };
            format!("\n{indent}{text}{gap}{keys}")
        };
        // A blank row keeps this line clear of the input.
        if view
            .running
            .as_ref()
            .is_some_and(|r| r.approval.is_none() && !r.stopping)
        {
            let keys = hint_keys::fit(
                &[("Enter", "queue"), ("F3", "steer"), ("Ctrl+C", "stop")],
                available,
                color,
            );
            return format!("\n{indent}{keys}");
        }
        if view.quitting && line.is_empty() {
            let keys = hint_keys::fit(&[("Ctrl+C", "again to quit")], available, color);
            return format!("\n{indent}{keys}");
        }
        if view.running.is_none() && !view.queue.is_empty() {
            let text = format!("{} queued (paused)", view.queue.len());
            return with_key(&text, ("F7", "resume"));
        }
        let distance = view.timeline.remaining();
        if distance > 0 {
            return with_key(&format!("↓ {distance} more lines"), ("Ctrl+End", "latest"));
        }
        if view.narrow && columns < panel::MIN_COLUMNS {
            let text = format!(
                "The stats panel needs a window {} columns wide. This one has {columns}.",
                panel::MIN_COLUMNS
            );
            let text = theme::fit(&text, available);
            return format!("\n{indent}{}", theme::tint(&p, theme::MUTED, &text));
        }
        let folder = tilde(&view.cwd);
        let row = if view.no_provider() {
            let left = theme::tint(&p, theme::AMBER, "no provider yet");
            split_row(&folder, &left, &view.footer[1..], available, &p)
        } else if let Some(last) = view.last.as_ref().filter(|_| view.timeline.is_empty()) {
            // The header above names the model already.
            let title = theme::fit(last, 40);
            let left = format!(
                "{}{}  {}",
                theme::tint(&p, theme::DIM, "last: "),
                theme::tint(&p, theme::MUTED, &title),
                theme::tint(&p, theme::SAGE, "/resume")
            );
            split_row(&folder, &left, &view.footer[1..], available, &p)
        } else {
            let checks = view.timeline.checks();
            status_row(&folder, checks, &view.footer, available, &p)
        };
        format!("\n{indent}{row}")
    }
}

/// The folder and what else there is to say at the left edge, and `parts` at
/// the right one. Where they do not all fit, the folder is cut to its last name
/// and then goes, and after it the rest of what is at the left.
fn split_row(folder: &str, left: &str, parts: &[String], width: usize, p: &Paint) -> String {
    let taken = markdown::clean(left).width();
    let (left, taken) = if taken + 24 <= width {
        (left, taken)
    } else {
        ("", 0)
    };
    let info = footer_text(parts, usize::MAX).width();
    let gap = if taken > 0 { 3 } else { 0 };
    let folder = short_folder(folder, width.saturating_sub(info + 3 + taken + gap));
    let (left, taken) = if folder.is_empty() {
        (left.to_owned(), taken)
    } else {
        let cells = folder.width() + gap + taken;
        let folder = theme::tint(p, theme::DIM, &folder);
        (format!("{folder}{}{left}", " ".repeat(gap)), cells)
    };
    let info = footer_text(parts, width - taken - if taken > 0 { 3 } else { 0 });
    format!(
        "{left}{}{}",
        " ".repeat(width.saturating_sub(taken + info.width())),
        theme::tint(p, theme::DIM, &info)
    )
}

/// The folder in `room` cells: whole, by its last name, or not at all.
fn short_folder(folder: &str, room: usize) -> String {
    let folder = listing::inline(folder);
    if folder.width() <= room {
        return folder;
    }
    folder
        .rsplit_once(std::path::MAIN_SEPARATOR)
        .map(|(_, last)| format!("…{}{last}", std::path::MAIN_SEPARATOR))
        .filter(|short| short.width() <= room)
        .unwrap_or_default()
}

/// The folder and the light for the checks at the left edge, and the model,
/// effort and permissions at the right one.
fn status_row(
    folder: &str,
    checks: Option<bool>,
    parts: &[String],
    width: usize,
    p: &Paint,
) -> String {
    let light = checks.map(|passing| {
        let (tone, text) = if passing {
            (theme::SAGE, "check passing")
        } else {
            (theme::AMBER, "check failing")
        };
        format!(
            "{} {}",
            theme::tint(p, tone, "●"),
            theme::tint(p, theme::MUTED, text)
        )
    });
    split_row(folder, &light.unwrap_or_default(), parts, width, p)
}

fn footer_text(parts: &[String], available: usize) -> String {
    let fit = |text: &str| text.width() <= available;
    let full = parts
        .iter()
        .map(|s| s.split_once(" via ").map_or(s.as_str(), |(name, _)| name))
        .collect::<Vec<_>>()
        .join(" · ");
    if fit(&full) {
        return full;
    }
    // A long model name must not hide whether Sage asks before acting. Show
    // complete fields, preferring permissions to the model and the effort.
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
        let part = one_line(part, available);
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
/// file, and the message goes on. `picked` is whether the arrows chose the entry.
fn enter_for(line: &str, picked: bool) -> ReedlineEvent {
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
        Some((_, arg)) if arg.trim().is_empty() && !picked => {
            ReedlineEvent::Multiple(vec![ReedlineEvent::Esc, ReedlineEvent::Submit])
        }
        _ => ReedlineEvent::Multiple(vec![ReedlineEvent::Enter, ReedlineEvent::Submit]),
    }
}

/// While a turn owns the prompt, accept an open menu without submitting the
/// Reedline buffer. The host can then distinguish chat, local commands and a
/// draft that must stay put. Enter fills in an argument only if the arrows chose it.
fn live_enter_for(line: &str, picked: bool) -> ReedlineEvent {
    let dispatch = ReedlineEvent::ExecuteHostCommand("run-queue".into());
    let trimmed = line.trim_start();
    if line.contains('\n') || trimmed.starts_with('!') {
        return ReedlineEvent::Multiple(vec![ReedlineEvent::Esc, dispatch]);
    }
    if trimmed.starts_with('/') && !trimmed.starts_with("//") {
        let mut events = Vec::new();
        if picked || !trimmed.contains(char::is_whitespace) {
            events.push(ReedlineEvent::MenuAccept);
        }
        events.extend([ReedlineEvent::Esc, dispatch]);
        return ReedlineEvent::Multiple(events);
    }
    ReedlineEvent::UntilFound(vec![ReedlineEvent::MenuAccept, dispatch])
}

#[derive(Debug, PartialEq, Eq)]
enum LiveInput {
    Chat,
    Read,
    SetPermissions,
    Queue,
    Wait,
}

fn live_input(draft: &str) -> LiveInput {
    let text = draft.trim();
    if draft.contains('\n') {
        // The core also interprets goal directives. Never send them through the
        // live queue disguised as a multiline chat message.
        return if text.split_whitespace().next() == Some("/goal") {
            LiveInput::Wait
        } else {
            LiveInput::Chat
        };
    }
    if text.starts_with('!') {
        return LiveInput::Wait;
    }
    if !text.starts_with('/') || text.starts_with("//") {
        return LiveInput::Chat;
    }
    let body = &text[1..];
    let (name, arg) = body.split_once(char::is_whitespace).unwrap_or((body, ""));
    if matches!(name, "permissions" | "autonomy") && matches!(arg.trim(), "ask" | "auto") {
        return LiveInput::SetPermissions;
    }
    match (name, arg.trim().is_empty()) {
        (
            "help" | "?" | "commands" | "status" | "cost" | "stats" | "panel" | "usage" | "tools"
            | "thinking" | "thoughts",
            _,
        )
        | (
            "effort" | "mode" | "permissions" | "autonomy" | "cd" | "provider" | "providers"
            | "model" | "models" | "skills" | "skill",
            true,
        ) => LiveInput::Read,
        (
            "effort" | "mode" | "provider" | "providers" | "model" | "models" | "skills" | "skill",
            false,
        )
        | ("rename" | "progress" | "verbose", _) => LiveInput::Queue,
        // Shells, login and commands which change sessions or start a separate
        // task still require an explicit Enter when idle.
        _ => LiveInput::Wait,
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
        if let TermEvent::Resize(w, h) = event {
            // The alternate screen starts at row zero. Reedline would otherwise
            // infer a different origin from the pre-resize cursor position.
            eprint!("\x1b[H");
            return ReedlineEvent::Resize(w, h);
        }
        if let TermEvent::Mouse(mouse) = event {
            let mut view = self.view.lock().unwrap();
            if matches!(
                mouse.kind,
                term::MouseEventKind::ScrollUp | term::MouseEventKind::ScrollDown
            ) && mouse.modifiers.is_empty()
            {
                let down = mouse.kind == term::MouseEventKind::ScrollDown;
                if view.panel.wheel(usize::from(mouse.column), down) {
                    return ReedlineEvent::Repaint;
                }
            }
            let pressed = mouse.kind == term::MouseEventKind::Down(term::MouseButton::Left);
            // The list is in front of the conversation it covers.
            if pressed && let Some(on_entry) = view.place.press(mouse.column, mouse.row) {
                return if on_entry {
                    palette::PRESSED
                } else {
                    ReedlineEvent::None
                };
            }
            return if view.timeline.mouse(mouse) {
                ReedlineEvent::Repaint
            } else if mouse.modifiers.is_empty() && view.place.open && pressed {
                ReedlineEvent::Mouse {
                    column: mouse.column,
                    row: mouse.row,
                    button: reedline::MouseButton::Left,
                }
            } else {
                ReedlineEvent::None
            };
        }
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
            && key.kind == KeyEventKind::Press
        {
            let mut view = self.view.lock().unwrap();
            // Said once, until the next key.
            view.narrow = false;
            let running = view.running.is_some();
            if running && key.code == KeyCode::Enter && key.modifiers == KeyModifiers::NONE {
                return live_enter_for(&view.typed, view.place.picked);
            }
            drop(view);
            let command = match (key.code, key.modifiers, running) {
                (KeyCode::F(3), KeyModifiers::NONE, true) => Some("run-steer"),
                (KeyCode::F(5), KeyModifiers::NONE, true) => Some("run-allow"),
                (KeyCode::F(6), KeyModifiers::NONE, true) => Some("run-deny"),
                (KeyCode::F(7), KeyModifiers::NONE, false) => Some("run-resume-queue"),
                (KeyCode::Char('b'), KeyModifiers::CONTROL, _) => Some("stats-panel"),
                (KeyCode::Char('c'), KeyModifiers::CONTROL, true) => Some("run-stop"),
                (KeyCode::Char('d'), KeyModifiers::CONTROL, true) => Some("run-keep"),
                _ => None,
            };
            if let Some(command) = command {
                return ReedlineEvent::ExecuteHostCommand(command.into());
            }
        }
        if let TermEvent::Key(key) = &event
            && key.code == KeyCode::Esc
            && let Some(menu) = &mut self.view.lock().unwrap().disk_menu
        {
            menu.rows = None;
        }
        if let TermEvent::Key(key) = &event {
            let mut view = self.view.lock().unwrap();
            if key.code == KeyCode::F(2)
                && key.modifiers == KeyModifiers::SHIFT
                && view.running.as_ref().is_none_or(|r| r.approval.is_none())
            {
                view.timeline.next_control();
                return ReedlineEvent::Repaint;
            }
            if key.code == KeyCode::End && key.modifiers == KeyModifiers::CONTROL {
                view.timeline.follow();
                return ReedlineEvent::Repaint;
            }
            if key.modifiers.is_empty() && matches!(key.code, KeyCode::PageUp | KeyCode::PageDown) {
                let down = key.code == KeyCode::PageDown;
                if let Some(approval) = view.running.as_mut().and_then(|r| r.approval.as_mut())
                    && approval.open
                {
                    approval.page = if down {
                        approval.page.saturating_add(1)
                    } else {
                        approval.page.saturating_sub(1)
                    };
                } else {
                    view.timeline.page(down);
                }
                return ReedlineEvent::Repaint;
            }
            if (key.code == KeyCode::F(2) && key.modifiers.is_empty())
                || (key.code == KeyCode::Char('o') && key.modifiers == KeyModifiers::CONTROL)
            {
                if let Some(approval) = view.running.as_mut().and_then(|r| r.approval.as_mut()) {
                    approval.open = !approval.open;
                    approval.page = 0;
                } else if key.code == KeyCode::F(2) {
                    view.timeline.toggle_focused();
                }
                return ReedlineEvent::Repaint;
            }
        }
        // Conversion was already validated by Reedline. Keep its default
        // keyboard handling for ordinary edits and menu navigation.
        let Ok(raw) = ReedlineRawEvent::try_from(event) else {
            return ReedlineEvent::None;
        };
        match self.inner.parse_event(raw) {
            ReedlineEvent::Enter => {
                let view = self.view.lock().unwrap();
                enter_for(&view.typed, view.place.picked)
            }
            other => other,
        }
    }

    fn edit_mode(&self) -> PromptEditMode {
        self.inner.edit_mode()
    }
}

/// A line that ends in `\` goes on to the next.
struct Continues;

struct SentHighlight(Shared, ExampleHighlighter);

impl Highlighter for SentHighlight {
    fn highlight(&self, line: &str, cursor: usize) -> StyledText {
        line.clone_into(&mut self.0.lock().unwrap().draft);
        let mut styled = self.1.highlight(line, cursor);
        let (breaks, _) = wrap_input(line, usize::from(terminal_dimensions().0));
        let mut from = 0;
        for (_, text) in &mut styled.buffer {
            let to = from + text.len();
            for &at in breaks.iter().filter(|at| (from..to).contains(at)) {
                text.replace_range(at - from..=at - from, "\n");
            }
            from = to;
        }
        styled
    }
}

impl Validator for Continues {
    fn validate(&self, line: &str) -> ValidationResult {
        if line.ends_with('\\') {
            ValidationResult::Incomplete
        } else {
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
    keys.add_binding(
        KeyModifiers::NONE,
        KeyCode::Tab,
        // Fill in the chosen entry, then offer what can follow it.
        ReedlineEvent::Multiple(vec![
            ReedlineEvent::MenuAccept,
            ReedlineEvent::Menu(MENU.into()),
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
    // Left/Right edit the input, also while a list is open. Pin the
    // completer at column zero rather than moving it with the caret.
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
        .with_marker(&prompt_mark(usize::from(terminal_dimensions().0), false))
        .with_text_style(Style::new().fg(Color::Fixed(ACCENT)))
        .with_selected_text_style(Style::new().fg(Color::Fixed(151)).on(Color::Fixed(236)))
        .with_description_text_style(Style::new().dimmed())
        .with_match_text_style(Style::new().bold())
        .with_selected_match_text_style(
            Style::new()
                .bold()
                .fg(Color::Fixed(151))
                .on(Color::Fixed(236)),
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
        .with_mouse_click(reedline::MouseClickMode::Enabled)
        .with_edit_mode(Box::new(Keys {
            inner: Emacs::new(keys),
            view: view.clone(),
        }))
        .with_completer(Box::new(Complete { view: view.clone() }))
        .with_menu(ReedlineMenu::EngineCompleter(Box::new(
            palette::Palette::new(menu, view.clone()),
        )))
        .with_history(Box::new(private_history::PrivateHistory(*history)))
        .with_history_exclusion_prefix(Some(" ".into()))
        .with_validator(Box::new(Continues))
        .with_highlighter(Box::new(SentHighlight(
            view.clone(),
            ExampleHighlighter::new(vec![]),
        )))
        .with_hinter(Box::new(Placeholder(color, view.clone())))
        .with_cursor_config(CursorConfig {
            emacs: color.then_some(SetCursorStyle::BlinkingBar),
            ..CursorConfig::default()
        })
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

struct Chat {
    permission_path: PathBuf,
    h: Harness,
    paint: Paint,
    color: bool,
    view: Shared,
    terminal_ui: Controls,
    active: Option<tokio::task::JoinHandle<Outcome>>,
    follow_ups: FollowUps,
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
    /// A message there was no provider for. It comes back once there is one.
    unsent: Option<String>,
    /// Text to put into the input before the next line is read.
    draft: Option<String>,
    updater: crate::update::Updater,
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
    fn output(&self, text: String) {
        self.view.lock().unwrap().timeline.output(text);
    }

    fn field(&self, label: String, value: &str, column: usize, dim: bool) {
        self.view
            .lock()
            .unwrap()
            .timeline
            .list_row(listing::Listing::Field {
                label,
                value: value.to_owned(),
                column,
                dim,
            });
    }

    fn add_chip_result(&self, label: &str, value: &str, kind: command_card::Kind) -> bool {
        self.view
            .lock()
            .unwrap()
            .timeline
            .command_result(label, value, kind)
    }

    fn note(&self, text: &str) {
        if !self.add_chip_result("", text, command_card::Kind::Normal) {
            self.field(String::new(), text, 2, true);
        }
    }

    fn ok(&self, text: &str) {
        if self.add_chip_result("", text, command_card::Kind::Success) {
            return;
        }
        self.field(self.accent("✓"), text, 4, false);
    }

    fn fail(&self, text: &str) {
        if self.add_chip_result("", text, command_card::Kind::Error) {
            return;
        }
        self.view
            .lock()
            .unwrap()
            .timeline
            .list_row(listing::Listing::Field {
                label: theme::tint(&self.paint, theme::RED, "×"),
                value: text.to_owned(),
                column: 4,
                dim: false,
            });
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
            _ => parts.push(format!("{NO_PROVIDER}: /connect")),
        }
        parts.push(format!("effort {}", self.effort_label()));
        parts.push(format!("permissions {}", self.autonomy));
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
        let start = self.session.is_none() && self.view.lock().unwrap().timeline.is_empty();
        let last = start.then(|| self.h.list()).and_then(|all| {
            session_picker::latest_in_folder(&all, &self.cwd)
                .map(|meta| listing::inline(&meta.title))
                .filter(|title| !title.is_empty())
        });
        let meta = self.meta();
        let mut view = self.view.lock().unwrap();
        let mut panel = std::mem::take(&mut view.panel);
        if panel.session != self.session {
            panel.open(self.session.clone(), &[]);
        }
        let named = |name: &'static str, part: &str| (name, part.to_owned());
        panel.facts = vec![
            named("Folder", &tilde(&self.cwd)),
            named("Model", model.as_deref().unwrap_or("none")),
            named("Effort", &self.effort_label()),
            named("Permissions", &self.autonomy),
        ];
        panel.status = meta.as_ref().map_or("not started", state_word).to_owned();
        if let Some(meta) = &meta {
            panel.title.clone_from(&meta.title);
            panel.simulated = meta.simulated;
            if !meta.skills.is_empty() {
                panel.facts.push(("Skills", meta.skills.join(", ")));
            }
            if view.running.is_none() {
                panel.set_stats(&meta.stats);
            }
        }
        let timeline = std::mem::take(&mut view.timeline);
        let running = view.running.take();
        *view = View {
            running,
            queue: self.follow_ups.texts(),
            queue_paused: self.follow_ups.paused,
            quitting: self.quitting,
            narrow: view.narrow,
            panel,
            last,
            files: None,
            timeline,
            cwd: self.cwd.clone(),
            typed: String::new(),
            draft: String::new(),
            footer: parts,
            providers,
            models,
            disk_menu: Some(DiskMenu {
                h: self.h.clone(),
                rows: None,
            }),
            // An open list stays open.
            place: std::mem::take(&mut view.place),
        };
    }

    fn help(&self) {
        let add = |name: &str, description: &str| {
            if !self.add_chip_result(name, description, command_card::Kind::Help) {
                self.field(self.accent(name), description, 33, true);
            }
        };
        let interactive = self.color;
        if !interactive {
            self.output(String::new());
        }
        for c in COMMANDS {
            add(format!("/{} {}", c.name, c.args).trim_end(), c.about);
        }
        if !interactive {
            self.output(String::new());
        }
        for (key, about) in [
            ("@path", "attach a file"),
            ("!command", "run a command the model won't see"),
            ("Tab", "complete a command or path"),
            ("Click tools, thinking", "open or close it"),
            ("Click a tool", "show its input and output"),
            ("Wheel, PgUp, PgDn", "scroll"),
            ("Ctrl+End", "jump to the latest message"),
            ("Shift+drag", "select text"),
            ("F2", "open or close the selected item"),
            ("Shift+F2", "select the next item"),
            ("Ctrl+O", "inspect a command before you allow it"),
            ("Ctrl+R", "search your messages"),
            ("Alt+Enter, \\", "new line"),
            ("Enter while working", "queue your message"),
            ("F3 while working", "stop and send your message"),
            ("F5 / F6", "allow / deny a request"),
            ("F7", "resume the queue"),
            ("Ctrl+B", "show or hide the stats panel"),
            ("Ctrl+A", "select all you typed"),
            #[cfg(windows)]
            ("Alt+V", "paste"),
            ("Ctrl+C", "stop; press twice to quit"),
            ("Ctrl+D", "quit"),
        ] {
            add(key, about);
        }
        if !interactive {
            self.output(String::new());
        }
        // The list is longer than most screens: start at its top.
        self.view.lock().unwrap().timeline.show_from_top();
    }

    fn begin_command_echo(&self, text: &str) {
        // A goal is sent as a message of its own, which already shows it.
        if names_a_key(text)
            || live_input(text) == LiveInput::SetPermissions
            || matches!(text.trim(), "/stats" | "/panel")
            || (text.split_whitespace().next() == Some("/goal") && !asks_about_goal(text))
        {
            return;
        }
        if self.color {
            self.view.lock().unwrap().timeline.begin_command(text);
        } else {
            self.field("›".into(), text, 4, false);
        }
    }

    fn end_command_echo(&self) {
        self.view.lock().unwrap().timeline.end_command();
    }

    /// Runs one line: a command, a shell command, or a message.
    fn line(&mut self, text: &str) -> Flow {
        let multiline = text.contains('\n');
        let text = text.trim();
        // A pasted multiline draft is data, never a slash or shell command.
        if !multiline {
            if let Some(command) = text.strip_prefix('!') {
                self.begin_command_echo(text);
                self.shell(command.trim());
                self.end_command_echo();
                return Flow::Go;
            }
            if opens_a_list(text) {
                return self.command(text);
            }
            if text.starts_with('/') && !text.starts_with("//") {
                self.begin_command_echo(text);
                let result = self.command(text);
                self.end_command_echo();
                return result;
            }
        }
        self.message(text, false);
        Flow::Go
    }

    fn command(&mut self, text: &str) -> Flow {
        let body = text.trim_start_matches('/');
        let (name, arg) = body.split_once(char::is_whitespace).unwrap_or((body, ""));
        let arg = arg.trim();
        match name {
            "help" | "?" | "commands" => self.help(),
            "exit" | "quit" | "q" => return Flow::Quit,
            "new" | "reset" => {
                self.view
                    .lock()
                    .unwrap()
                    .timeline
                    .clear_preserving_command();
                self.session = None;
                self.pending = Changes::default();
                self.choices.clear();
                self.ok("new session: your next message starts it");
                self.output(String::new());
            }
            "clear" => {
                self.view.lock().unwrap().timeline.clear();
                self.session = None;
                self.pending = Changes::default();
                self.choices.clear();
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
            "update" => {
                if self.active.is_some() || self.follow_ups.len() != 0 {
                    self.fail("Finish the current run and queued messages before updating.");
                } else {
                    match self.updater.run(arg) {
                        Ok(message) => self.note(&message),
                        Err(problem) => self.fail(&format!("Update not applied: {problem}")),
                    }
                }
            }
            "skills" | "skill" => self.skills(arg),
            "goal" if asks_about_goal(text) => {
                if self.session.is_none() {
                    self.fail("no goal yet: /goal <condition> sets one");
                } else {
                    // The answer goes into the box of this command once it is there.
                    self.end_command_echo();
                    self.message(text, false);
                }
            }
            "goal" => {
                self.message(text, false);
            }
            "init" => {
                self.end_command_echo();
                self.message(INIT, false);
            }
            "cd" => self.cd(arg),
            "diff" => self.diff(),
            "status" => self.status(),
            "stats" | "panel" => self.toggle_panel(),
            "cost" | "usage" => self.cost(),
            "copy" => self.copy_question(arg),
            "reply" => match self.activity_reply(arg) {
                Ok(Some(a)) => self.view.lock().unwrap().timeline.reply(a.events),
                Ok(None) => self.note("No completed replies yet."),
                Err(e) => self.fail(&e),
            },
            "tools" if arg.trim_start_matches('#').parse::<usize>().is_err() => self.tools(arg),
            "thinking" | "thoughts" => self.thinking(arg),
            "details" | "activity" | "tools" => match self.activity_reply(arg) {
                Ok(Some(a)) => self.output(activity::inline_block(
                    &a.events,
                    a.reply,
                    a.total,
                    self.columns().saturating_sub(6),
                    &self.paint,
                    self.verbose,
                )),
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

    fn tools(&self, arg: &str) {
        if arg.is_empty() {
            let mode = self.view.lock().unwrap().timeline.mode;
            return self.note(&format!(
                "Tool view is {}. Use /tools compact or /tools full.",
                mode.name()
            ));
        }
        let Some(mode) = activity::ToolView::parse(arg) else {
            return self.fail("Use /tools compact or /tools full.");
        };
        self.view.lock().unwrap().timeline.set_mode(mode);
        let path = self.permission_path.with_file_name("cli-tools.txt");
        if let Err(e) = sage_core::resume::write_atomic(&path, mode.name().as_bytes()) {
            self.fail(&format!(
                "Applied {} for this chat. Could not save preference ({e})",
                mode.name()
            ));
        } else {
            self.ok(&format!("Tool view · {}", mode.name()));
        }
    }

    fn thinking(&self, arg: &str) {
        let mut view = self.view.lock().unwrap();
        let shown = match arg {
            "" => !view.timeline.thoughts,
            "on" => true,
            "off" => false,
            _ => {
                drop(view);
                return self.fail("Use /thinking, /thinking on or /thinking off.");
            }
        };
        view.timeline.set_thoughts(shown);
        drop(view);
        self.ok(if shown {
            "Thinking on: click it above an answer to read it"
        } else {
            "Thinking off"
        });
        let word = if shown { "on" } else { "off" };
        let path = self.permission_path.with_file_name("cli-thinking.txt");
        if let Err(e) = sage_core::resume::write_atomic(&path, word.as_bytes()) {
            self.fail(&format!("Could not save this for the next chat ({e})"));
        }
    }

    fn sessions(&mut self) {
        let all = self.h.list();
        if all.is_empty() {
            self.under_command("/sessions", |chat| chat.note("no sessions yet"));
            return;
        }
        if self.active.is_none()
            && std::io::stdin().is_terminal()
            && std::io::stderr().is_terminal()
        {
            // Render the same idle chat behind the modal, without the submitted draft.
            self.refresh();
            let picked = tokio::task::block_in_place(|| {
                session_picker::pick(&all, self.session.as_deref(), &self.view, self.color)
            });
            match picked {
                Ok(Some(id)) => self.resume(&id),
                Ok(None) => {}
                Err(error) => {
                    self.fail(&format!("Could not open the list of sessions: {error}"));
                    self.session_listing(&all);
                }
            }
        } else {
            self.session_listing(&all);
        }
    }

    /// Shows `command` as if it had been typed, with what `run` prints in its box.
    fn under_command(&mut self, command: &str, run: impl FnOnce(&mut Self)) {
        let open = self.view.lock().unwrap().timeline.in_command();
        if open {
            return run(self);
        }
        self.begin_command_echo(command);
        run(self);
        self.end_command_echo();
    }

    /// Whether a list can take over the input: not while a run is drawn above it.
    fn can_pick(&self) -> bool {
        self.active.is_none() && std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
    }

    fn pick(&mut self, list: picker::List<'_>) -> Option<picker::Choice> {
        // The same idle chat, without the submitted draft.
        self.refresh();
        match tokio::task::block_in_place(|| picker::pick(list, &self.view, self.color)) {
            Ok(choice) => choice,
            Err(error) => {
                self.fail(&format!("Could not open the list: {error}"));
                None
            }
        }
    }

    fn fill(
        &mut self,
        title: &str,
        fields: Vec<picker::Field<'_>>,
        note: &str,
    ) -> Option<Vec<String>> {
        self.refresh();
        let form = || picker::fill(title, fields, note, &self.view, self.color);
        match tokio::task::block_in_place(form) {
            Ok(filled) => filled,
            Err(error) => {
                self.fail(&format!("Could not ask for it: {error}"));
                None
            }
        }
    }

    fn session_listing(&self, all: &[SessionMeta]) {
        for m in all.iter().take(15) {
            self.view
                .lock()
                .unwrap()
                .timeline
                .list_row(listing::Listing::Session {
                    id: listing::inline(&m.id),
                    current: Some(&m.id) == self.session.as_ref(),
                    status: state_word(m),
                    turns: m.stats.turns,
                    model: listing::inline(&m.model),
                    title: listing::inline(&m.title),
                    closed: m.why_closed.as_deref().map(listing::inline),
                });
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
            session_picker::latest_in_folder(&all, &self.cwd)
                .into_iter()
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
        {
            let mut view = self.view.lock().unwrap();
            view.timeline.clear();
            view.panel.open(Some(meta.id.clone()), &events);
        }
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
        self.choices.clear();
        let replies = activity::replies(&events);
        if let Some(last) = replies.last() {
            if let Some(labels) = last.iter().rev().find_map(|e| match &e.kind {
                EventKind::Question { choices, .. } => {
                    Some(choices.iter().map(|c| c.label.clone()).collect())
                }
                _ => None,
            }) {
                self.choices = labels;
            }
            // Recreate only complete requests.
            let mut view = self.view.lock().unwrap();
            for reply in replies {
                if let Some(text) = reply.iter().find_map(|e| match &e.kind {
                    EventKind::User { text, .. } => Some(text.as_str()),
                    _ => None,
                }) {
                    view.timeline.message(text);
                }
                view.timeline.reply(reply.to_vec());
            }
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

    fn show_queue(&self) {
        let mut view = self.view.lock().unwrap();
        view.queue = self.follow_ups.texts();
        view.queue_paused = self.follow_ups.paused;
        self.terminal_ui.changed();
    }

    fn run_notice(&self, message: impl Into<String>) {
        let message = message.into();
        let mut view = self.view.lock().unwrap();
        if let Some(running) = &mut view.running {
            running.warning = Some(format!("  {message}"));
        } else {
            view.timeline.output(format!("  {message}"));
        }
        self.terminal_ui.changed();
    }

    fn editor_command(&mut self, text: &str) {
        self.begin_command_echo(text);
        let flow = self.command(text);
        self.end_command_echo();
        debug_assert!(matches!(flow, Flow::Go));
        self.terminal_ui.changed();
    }

    fn dispatch_next(&mut self) {
        if !self.follow_ups.ready() || self.active.is_some() {
            return;
        }
        if self.session != self.follow_ups.session {
            self.follow_ups.hold();
            self.show_queue();
            self.run_notice("Resume the original session to continue its queue.");
            return;
        }
        // Settings run in FIFO order after the original turn finishes. They
        // never become provider prompts and never overlap an in-flight turn.
        while let Some(item) = self.follow_ups.pop() {
            match item {
                Queued::Command(text) => self.editor_command(&text),
                Queued::Message(text) => {
                    if !self.message(&text, true) {
                        self.follow_ups.restore(Queued::Message(text));
                    }
                    break;
                }
            }
        }
        self.show_queue();
    }

    async fn finish_watched(&mut self) {
        let Some(active) = self.active.take() else {
            return;
        };
        let outcome = active.await.unwrap_or(Outcome::Closed);
        {
            let mut view = self.view.lock().unwrap();
            view.running = None;
            let events = view.timeline.finish_live();
            if matches!(outcome, Outcome::Finished(_)) {
                self.choices = events
                    .iter()
                    .rev()
                    .find_map(|event| match &event.kind {
                        EventKind::Question { choices, .. } => {
                            Some(choices.iter().map(|choice| choice.label.clone()).collect())
                        }
                        _ => None,
                    })
                    .unwrap_or_default();
            }
        }
        match outcome {
            Outcome::Finished(status) => {
                if matches!(
                    status,
                    FinishStatus::Error | FinishStatus::Incomplete | FinishStatus::Budget
                ) {
                    self.follow_ups.hold();
                }
            }
            Outcome::Goal(message) => {
                self.view.lock().unwrap().timeline.command_answer(&message);
            }
            Outcome::Closed => {
                self.follow_ups.hold();
                self.run_notice(
                    "Session closed before a reply arrived. Queued messages were kept.",
                );
            }
        }
        self.show_queue();
        self.dispatch_next();
    }

    /// Shows or hides the panel, and keeps that for the next chat.
    fn toggle_panel(&self) {
        let mut view = self.view.lock().unwrap();
        view.panel.on = !view.panel.on;
        let (columns, rows) = terminal_dimensions();
        let fits = panel::cells(columns.into(), rows.into()).is_some();
        view.narrow = view.panel.on && !fits;
        let word = if view.panel.on { "on" } else { "off" };
        drop(view);
        let path = self.permission_path.with_file_name("cli-panel.txt");
        let _ = sage_core::resume::write_atomic(&path, word.as_bytes());
        self.terminal_ui.changed();
    }

    /// The columns of the conversation: those the panel leaves.
    fn columns(&self) -> usize {
        let (columns, rows) = terminal_dimensions();
        let cells = panel::cells(columns.into(), rows.into())
            .filter(|_| self.view.lock().unwrap().panel.on);
        width() - cells.unwrap_or(0)
    }

    fn run_key(&mut self, command: &str, editor: &mut Reedline) -> bool {
        if command == "stats-panel" {
            self.toggle_panel();
            return true;
        }
        if command == "run-resume-queue" {
            if self.follow_ups.len() != 0 && self.active.is_none() {
                self.follow_ups.paused = false;
                self.dispatch_next();
                self.refresh();
            }
            return true;
        }
        let Some(id) = self.session.as_deref() else {
            return false;
        };
        if self.active.is_none() || !command.starts_with("run-") {
            return false;
        }
        match command {
            "run-keep" => self.run_notice("Ctrl+C stops the run and keeps your draft."),
            "run-allow" | "run-deny" => {
                let pending = self.view.lock().unwrap().running.as_ref().and_then(|run| {
                    run.approval
                        .as_ref()
                        .filter(|_| !run.stopping)
                        .map(|p| p.id)
                });
                if let Some(approval) = pending {
                    let result = self.h.approve(id, approval, command == "run-allow");
                    if result.is_ok() {
                        if let Some(run) = &mut self.view.lock().unwrap().running
                            && run.approval.as_ref().is_some_and(|p| p.id == approval)
                        {
                            run.approval = None;
                        }
                        self.run_notice(if command == "run-allow" {
                            "Allowed"
                        } else {
                            "Denied"
                        });
                    } else if let Err(problem) = result {
                        self.run_notice(problem);
                    }
                }
            }
            "run-stop" => {
                if let Err(problem) = self.h.stop(id) {
                    self.run_notice(problem);
                } else {
                    self.follow_ups.hold();
                    if let Some(run) = &mut self.view.lock().unwrap().running {
                        run.stopping = true;
                        run.steering = false;
                    }
                    self.show_queue();
                }
            }
            "run-queue" | "run-steer" => {
                let steer = command == "run-steer";
                let draft = editor.current_buffer_contents().replace("\\\n", "\n");
                let text = draft.trim();
                if text.is_empty() {
                    return true;
                }
                let input = live_input(&draft);
                if steer && input != LiveInput::Chat {
                    self.run_notice("F3 steers with chat text, not commands.");
                    return true;
                }
                let item = match input {
                    LiveInput::Chat => Queued::Message(text.to_owned()),
                    LiveInput::Queue => Queued::Command(text.to_owned()),
                    LiveInput::Read | LiveInput::SetPermissions => {
                        editor.run_edit_commands(&[EditCommand::Clear]);
                        if let Some(run) = &mut self.view.lock().unwrap().running {
                            run.warning = None;
                        }
                        self.editor_command(text);
                        if input == LiveInput::SetPermissions {
                            self.refresh();
                        }
                        return true;
                    }
                    LiveInput::Wait => {
                        self.run_notice("To run this, press Enter when idle.");
                        return true;
                    }
                };
                if self.follow_ups.len() >= 16 {
                    self.run_notice("Queue is full; this draft was kept.");
                    return true;
                }
                if self.follow_ups.len() == 0 {
                    self.follow_ups.session = Some(id.to_owned());
                    self.follow_ups.paused = false;
                }
                if self.follow_ups.session.as_deref() != Some(id) {
                    self.run_notice(
                        "The queue belongs to a different session; this draft was kept.",
                    );
                    return true;
                }
                if steer {
                    let stopping = self
                        .view
                        .lock()
                        .unwrap()
                        .running
                        .as_ref()
                        .is_some_and(|run| run.stopping);
                    if stopping {
                        self.run_notice("Already stopping; this draft was kept.");
                        return true;
                    }
                    if let Err(problem) = self.h.stop(id) {
                        self.run_notice(problem);
                        return true;
                    }
                    if let Some(run) = &mut self.view.lock().unwrap().running {
                        run.stopping = true;
                        run.steering = true;
                    }
                }
                self.follow_ups.push(item, steer);
                editor.run_edit_commands(&[EditCommand::Clear]);
                self.show_queue();
            }
            _ => return false,
        }
        true
    }

    fn connect(&mut self, arg: &str) {
        let state = self.h.state();
        let mut words = arg.split_whitespace();
        let Some(first) = words.next() else {
            return self.connect_list(&state);
        };
        if first.starts_with("http://") || first.starts_with("https://") {
            let models: Vec<String> = words.map(String::from).collect();
            return self.connect_address(first, &models);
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
        let mut key = picker::Field::new("API key", "paste it here");
        key.secret = true;
        let note = "Saved on this computer. Only you can read it.";
        let Some(key) = self
            .fill(&info.name, vec![key], note)
            .and_then(|filled| filled.into_iter().next())
        else {
            return self.note("nothing changed");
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

    /// Every provider, and an address of one's own, to pick from.
    fn connect_list(&mut self, state: &sage_core::harness::AppState) {
        if !self.can_pick() {
            for p in &state.providers {
                self.field(listing::inline(&p.id), key_state(p).0, 18, true);
            }
            self.note("/connect <provider> stores a key · /connect <url> <model> adds an address");
            return;
        }
        let own = state.providers.iter().filter(|p| !p.custom);
        let own: Vec<_> = own.collect();
        let mut entries: Vec<_> = own
            .iter()
            .map(|p| {
                let (text, tone) = key_state(p);
                provider_entry(p).state(text, tone)
            })
            .collect();
        entries.push(picker::Entry::new(
            "Other address",
            "Ollama, LM Studio, vLLM and the like",
        ));
        let list = picker::List {
            title: "connect",
            enter: "add its key",
            entries,
            selected: 0,
            other: None,
        };
        match self.pick(list) {
            Some(picker::Choice::Entry(i)) if i < own.len() => {
                let id = own[i].id.clone();
                self.under_command(&format!("/connect {id}"), |chat| chat.connect(&id));
            }
            Some(_) => self.under_command("/connect", |chat| chat.connect_address("", &[])),
            None => {}
        }
    }

    /// Adds an OpenAI-compatible endpoint, asking for what was not typed. One
    /// that is there already gets the new address.
    fn connect_address(&mut self, address: &str, models: &[String]) {
        let field = |label, hint, text: String| {
            let mut field = picker::Field::new(label, hint);
            field.text = text;
            field
        };
        let mut key = picker::Field::new("API key", "none needed on your own computer");
        (key.secret, key.optional) = (true, true);
        let fields = vec![
            field("address", "http://localhost:11434/v1", address.to_owned()),
            field("model", "qwen3-coder", models.join(" ")),
            key,
        ];
        let Some(filled) = self.fill("your own address", fields, "") else {
            return self.note("nothing changed");
        };
        let [address, models, key] = filled.as_slice() else {
            return;
        };
        let models: Vec<String> = models.split_whitespace().map(String::from).collect();
        let name = address
            .split("://")
            .nth(1)
            .and_then(|rest| rest.split(['/', ':']).next())
            .filter(|host| !host.is_empty())
            .unwrap_or("custom")
            .to_string();
        if !address.starts_with("http://") && !address.starts_with("https://") {
            return self.fail("the address has to start with http:// or https://");
        }
        let state = self.h.state();
        let old = state.providers.iter().find(|p| p.custom && p.name == name);
        if let Some(old) = old
            && let Err(problem) = self.h.remove_provider(&old.id)
        {
            return self.fail(&problem);
        }
        match self.h.add_provider(&name, address, &models, key) {
            Ok(id) => {
                self.use_provider(&id, Some(models[0].clone()));
                let done = if old.is_some() { "changed" } else { "added" };
                self.ok(&format!("{done} {id}: {} via {address}", models[0]));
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
        // The message that had nowhere to go can be sent now.
        self.draft = self.unsent.take().or(self.draft.take());
    }

    fn provider(&mut self, arg: &str) {
        let state = self.h.state();
        let (current, _) = self.target();
        if arg.is_empty() {
            return self.provider_list(&state, current.as_deref());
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

    /// The providers to pick from. One without a key asks for it.
    fn provider_list(&mut self, state: &sage_core::harness::AppState, current: Option<&str>) {
        if !self.can_pick() {
            for p in &state.providers {
                let in_use = Some(p.id.as_str()) == current;
                let state = if in_use { "in use" } else { key_state(p).0 };
                let about = format!("{} · {state}", models_in_short(&p.models));
                self.field(listing::inline(&p.id), &about, 18, true);
            }
            self.note("/provider <id> switches · /connect <id> adds a key");
            return;
        }
        // Those that can be used come first.
        let mut all: Vec<_> = state.providers.iter().collect();
        all.sort_by_key(|p| (Some(p.id.as_str()) != current, !p.has_key && !p.custom));
        let entries = all.iter().map(|p| {
            if Some(p.id.as_str()) == current {
                provider_entry(p).state("in use", theme::SAGE)
            } else {
                let (text, tone) = key_state(p);
                provider_entry(p).state(text, tone)
            }
        });
        let list = picker::List {
            title: "provider",
            enter: "use, or add its key",
            entries: entries.collect(),
            selected: 0,
            other: None,
        };
        if let Some(picker::Choice::Entry(i)) = self.pick(list) {
            let id = all[i].id.clone();
            if all[i].has_key || all[i].custom {
                self.under_command(&format!("/provider {id}"), |chat| chat.provider(&id));
                return;
            }
            self.under_command(&format!("/connect {id}"), |chat| {
                chat.connect(&id);
                let keyed = chat.h.state().providers;
                let keyed = keyed.iter().any(|p| p.id == id && p.has_key);
                if keyed && chat.target().0.as_deref() != Some(&id) {
                    chat.provider(&id);
                }
            });
        }
    }

    /// The models of the provider in use. Any other name it serves can be typed.
    fn model_list(&mut self, provider: &str, current: Option<String>) {
        let state = self.h.state();
        let mut models = state
            .providers
            .iter()
            .find(|p| p.id == provider)
            .map(|p| p.models.clone())
            .unwrap_or_default();
        if let Some(current) = current.as_ref().filter(|c| !models.contains(c)) {
            models.insert(0, current.clone());
        }
        if !self.can_pick() {
            for m in &models {
                let mark = if Some(m) == current.as_ref() {
                    self.accent("●")
                } else {
                    " ".into()
                };
                self.field(mark, m, 4, false);
            }
            self.note(&format!(
                "/model <name> switches; any model {provider} serves will do"
            ));
            return;
        }
        let entries = models.iter().map(|m| {
            let entry = picker::Entry::new(m, "");
            if Some(m) == current.as_ref() {
                entry.state("in use", theme::SAGE)
            } else {
                entry
            }
        });
        let list = picker::List {
            title: "model",
            enter: "use",
            entries: entries.collect(),
            selected: models
                .iter()
                .position(|m| Some(m) == current.as_ref())
                .unwrap_or(0),
            other: Some("use this name"),
        };
        let name = match self.pick(list) {
            Some(picker::Choice::Entry(i)) => models[i].clone(),
            Some(picker::Choice::Typed(name)) => name,
            None => return,
        };
        self.under_command(&format!("/model {name}"), |chat| chat.model(&name));
    }

    fn model(&mut self, arg: &str) {
        let (provider, current) = self.target();
        let Some(provider) = provider else {
            return self.under_command("/model", |chat| {
                chat.fail("no provider yet: /connect adds one");
            });
        };
        if arg.is_empty() {
            return self.model_list(&provider, current);
        }
        self.use_provider(&provider, Some(arg.to_string()));
        self.ok(&format!("model {arg} via {provider}"));
    }

    fn effort(&mut self, arg: &str) {
        if arg.is_empty() {
            if self.add_chip_result("", &self.effort_label(), command_card::Kind::Effort) {
                return;
            }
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
        if !self.add_chip_result("", arg, command_card::Kind::Effort) {
            self.ok(&format!("effort {arg}"));
        }
    }

    fn mode(&mut self, arg: &str) {
        match arg {
            "" => self.note(&format!(
                "mode {} · /mode sage or /mode default (for new sessions)",
                self.start.mode.as_deref().unwrap_or("sage")
            )),
            "sage" | "default" => {
                self.start.mode = Some(arg.into());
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
                if self.active.is_some()
                    && let Some(id) = &self.session
                {
                    use sage_core::script::Autonomy;
                    let mode = if arg == "ask" {
                        Autonomy::Ask
                    } else {
                        Autonomy::Auto
                    };
                    if let Err(problem) = self.h.set_live_autonomy(id, mode) {
                        return self.fail(&problem);
                    }
                }
                self.start.autonomy = Some(arg.into());
                self.autonomy = arg.into();
                if let Err(e) =
                    sage_core::resume::write_atomic(&self.permission_path, arg.as_bytes())
                {
                    self.fail(&format!(
                        "Permissions changed for this chat only. Could not save ({e})"
                    ));
                }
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
            let lit = |name: &String| on.contains(name) || self.start.skills.contains(name);
            // The column of marks is only there when something is marked.
            let marked = all.iter().any(|s| lit(&s.name));
            for s in &all {
                let mark = match (marked, lit(&s.name)) {
                    (false, _) => String::new(),
                    (true, true) => format!("{} ", self.accent("●")),
                    (true, false) => "  ".into(),
                };
                let column = if marked { 17 } else { 15 };
                self.field(
                    format!("{mark}{:<12}", s.name),
                    &s.description,
                    column,
                    true,
                );
            }
            self.output(String::new());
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
                if self.session.take().is_some() {
                    self.pending = Changes::default();
                    self.choices.clear();
                    self.view
                        .lock()
                        .unwrap()
                        .timeline
                        .clear_preserving_command();
                    self.note("your next message starts a new session there");
                }
                self.ok(&format!("folder {}", tilde(&self.cwd)));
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
        let Some(stat) = git(&["diff", "--stat", "HEAD"]) else {
            // An unborn repository has no HEAD to diff against. Status still
            // includes every staged, unstaged, and untracked change.
            for line in short.lines() {
                self.output(format!("  {}", listing::inline(line)));
            }
            return;
        };
        for line in stat.lines() {
            let painted = line
                .replace('+', &self.paint.green("+"))
                .replace('-', &self.paint.red("-"));
            self.output(format!("  {painted}"));
        }
        let untracked: Vec<&str> = short
            .lines()
            .filter_map(|l| l.strip_prefix("?? "))
            .collect();
        if !untracked.is_empty() {
            self.output(format!(
                "  {} {}",
                self.paint.dim("new, untracked:"),
                untracked.join(", ")
            ));
        }
    }

    fn status(&self) {
        let state = self.h.state();
        let (provider, model) = self.target();
        let row = |name: &str, value: String| self.field(self.paint.dim(name), &value, 15, false);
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
        row("version", state.version.clone());
    }

    fn cost(&self) {
        match self.meta() {
            None => self.note("no session yet"),
            Some(meta) => {
                let stats = &meta.stats;
                let row = |name: &str, value: String, more: String| {
                    let more = theme::tint(&self.paint, theme::DIM, &more);
                    let gap = if more.is_empty() { "" } else { "   " };
                    let name = theme::tint(&self.paint, theme::MUTED, &format!("{name:<10}"));
                    let value = theme::tint(&self.paint, theme::BODY, &value);
                    self.output(format!("  {name}{value}{gap}{more}"));
                };
                let model = listing::inline(&meta.model);
                let (cost, about) = if meta.simulated {
                    ("none".into(), "a simulated run".into())
                } else if stats.priced {
                    let about = if stats.unpriced_usage {
                        "at list price, for a part of it"
                    } else {
                        "at list price"
                    };
                    (format!("${:.4}", stats.cost), about.into())
                } else {
                    ("unknown".into(), format!("no prices for {model}"))
                };
                let tokens = |n: u64| format!("{} tokens", crate::k(n));
                let cached = crate::pct(stats.cached_tokens, stats.prompt_tokens);
                let mut read = format!("{cached} from cache");
                if stats.estimated_usage && !meta.simulated {
                    read.push_str(", partly estimated");
                }
                let thought = if stats.reasoning_tokens > 0 {
                    format!("{} of them thinking", crate::k(stats.reasoning_tokens))
                } else {
                    String::new()
                };
                row(
                    "time",
                    sage_core::util::fmt_duration(stats.elapsed_ms),
                    String::new(),
                );
                row("cost", cost, about);
                row("read", tokens(stats.prompt_tokens), read);
                row("written", tokens(stats.output_tokens), thought);
                if self.verbose {
                    let printer = Printer {
                        paint: Paint { on: self.color },
                        verbose: false,
                        pending: None,
                        width: 0,
                    };
                    self.output(String::new());
                    self.output(super::indent(
                        &printer.stats_block(stats, meta.simulated),
                        "  ",
                        8,
                    ));
                }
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
        // Preserve the console for interactive programs and stream output
        // while keeping the result in the scrollable conversation.
        let result = tokio::task::block_in_place(|| -> std::io::Result<_> {
            use std::io::Read;
            let (mut output, writer) = std::io::pipe()?;
            cmd.current_dir(&self.cwd)
                .stdout(writer.try_clone()?)
                .stderr(writer);
            let mut child = cmd.spawn()?;
            drop(cmd);
            let mut bytes = std::collections::VecDeque::new();
            let mut omitted = 0usize;
            let mut chunk = [0; 8192];
            loop {
                let n = output.read(&mut chunk)?;
                if n == 0 {
                    break;
                }
                let _ = std::io::stderr().write_all(&chunk[..n]);
                omitted =
                    omitted.saturating_add(retain_shell_tail(&mut bytes, &chunk[..n], 128 * 1024));
            }
            if !bytes.is_empty() {
                if omitted > 0 {
                    self.note(&format!("Earlier shell output omitted ({omitted} bytes)."));
                }
                self.output(markdown::clean(&String::from_utf8_lossy(
                    bytes.make_contiguous(),
                )));
            }
            child.wait()
        });
        match result {
            Ok(status) if status.success() => {}
            Ok(status) => self.note(&format!(
                "exit {}",
                status.code().map_or("by signal".into(), |c| c.to_string())
            )),
            Err(e) => self.fail(&e.to_string()),
        }
    }

    /// Starts a run, leaving Reedline as the sole reader for the whole turn.
    fn message(&mut self, typed: &str, queued: bool) -> bool {
        if !queued && self.target().0.is_none() {
            // Said once, however often Enter is pressed.
            if self.unsent.as_deref() != Some(typed) {
                let mut view = self.view.lock().unwrap();
                view.timeline.message(typed);
                let p = &self.paint;
                view.timeline.output(format!(
                    "{} {}",
                    theme::tint(p, theme::AMBER, "!"),
                    theme::tint(
                        p,
                        theme::BODY,
                        "Sage needs a model provider before it can answer."
                    )
                ));
                view.timeline.output(format!(
                    "  {}{}{}",
                    theme::tint(p, theme::MUTED, "Type "),
                    theme::tint(p, theme::SAGE, "/connect"),
                    theme::tint(
                        p,
                        theme::MUTED,
                        " to pick one. Your message comes back after that."
                    )
                ));
            }
            self.unsent = Some(typed.to_owned());
            return false;
        }
        if asks_about_goal(typed) {
            // Shown as a command already.
        } else {
            let notes = attachment_notes(typed, &self.cwd, &self.paint);
            let mut view = self.view.lock().unwrap();
            view.timeline.message_with(typed, notes);
        }
        let mut text = typed.to_string();
        if let Ok(n) = text.trim().parse::<usize>()
            && (1..=self.choices.len()).contains(&n)
            && !queued
        {
            text = self.choices[n - 1].clone();
            self.note(&format!("→ {text}"));
        }
        self.choices.clear();
        let files = attachments(&text, &self.cwd);
        let (id, after) = if let Some(id) = self.session.clone() {
            let before = self.h.last_event_seq(&id).unwrap_or(0);
            if let Err(problem) = self.h.send_with_cli_title(
                &id,
                &text,
                &self.start.skills,
                &files,
                self.pending.clone(),
            ) {
                if queued {
                    self.run_notice(problem);
                } else {
                    self.fail(&problem);
                }
                return false;
            }
            (id, before)
        } else {
            let req = StartRequest {
                cwd: self.cwd.to_string_lossy().into_owned(),
                task: text,
                autonomy: Some(self.autonomy.clone()),
                interactive: true,
                auto_title: true,
                files,
                ..self.start.clone()
            };
            let meta = match self.h.start(req) {
                Ok(meta) => meta,
                Err(problem) => {
                    if queued {
                        self.run_notice(problem);
                    } else {
                        self.fail(&problem);
                    }
                    return false;
                }
            };
            self.start.goal = None;
            self.session = Some(meta.id.clone());
            // Before the first of its events.
            let mut view = self.view.lock().unwrap();
            view.panel.open(self.session.clone(), &[]);
            (meta.id, 0)
        };
        self.start.skills.clear();
        self.pending = Changes::default();

        self.view.lock().unwrap().running = Some(Running::new());
        self.active = Some(tokio::spawn(run_editor::watch(
            self.h.clone(),
            id,
            after,
            self.terminal_ui.clone(),
            self.verbose,
            self.progress,
            self.color,
        )));
        true
    }
}

/// Commands that open a list over the chat. They leave nothing behind when the list is closed.
fn opens_a_list(text: &str) -> bool {
    let mut words = text.split_whitespace();
    let command = words.next();
    !text.contains('\n')
        && match command {
            // The panel itself says that it worked.
            Some("/sessions" | "/history" | "/stats" | "/panel") => true,
            Some(
                "/provider" | "/providers" | "/model" | "/models" | "/connect" | "/login" | "/key",
            ) => words.next().is_none(),
            _ => false,
        }
}

/// `/goal` alone, which shows the goal, and the words that clear it.
fn asks_about_goal(text: &str) -> bool {
    use sage_core::goal::{Command, parse_command};
    matches!(parse_command(text), Some(command) if !matches!(command, Command::Set(_)))
}

/// What a list says about a provider's models: the first one, and how many there are.
fn models_in_short(models: &[String]) -> String {
    match models {
        [] => String::new(),
        [one] => one.clone(),
        [first, rest @ ..] => format!("{first} and {} more", rest.len()),
    }
}

fn provider_entry(p: &sage_core::harness::ProviderInfo) -> picker::Entry {
    let mut entry = picker::Entry::new(&p.name, &models_in_short(&p.models));
    entry.search = format!("{} {}", p.id, p.models.join(" "));
    entry
}

fn key_state(p: &sage_core::harness::ProviderInfo) -> (&'static str, theme::Tone) {
    if p.has_key {
        ("key set", theme::MUTED)
    } else if p.custom {
        ("", theme::DIM)
    } else {
        ("no key", theme::DIM)
    }
}

/// Retain the newest bytes in the transcript. Live terminal output is unaffected.
fn retain_shell_tail(tail: &mut std::collections::VecDeque<u8>, chunk: &[u8], cap: usize) -> usize {
    let overflow = tail.len().saturating_add(chunk.len()).saturating_sub(cap);
    tail.drain(..overflow.min(tail.len()));
    tail.extend(&chunk[chunk.len().saturating_sub(cap)..]);
    overflow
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

// Keep chat and its mouse reporting scoped to the interactive editor. The
// previous shell, native selection and scrollback return unchanged on exit.
struct Screen {
    active: bool,
    color: bool,
}
impl Screen {
    fn enter(color: bool) -> Self {
        let active = std::io::stderr().is_terminal()
            && execute!(std::io::stderr(), terminal::EnterAlternateScreen).is_ok();
        if active {
            #[cfg(windows)]
            let _ = execute!(std::io::stderr(), term::EnableMouseCapture);
            eprint!("\x1b[?1003h\x1b[?1006h");
            if color {
                eprint!("{}", theme::GROUND);
            }
        }
        Self { active, color }
    }
    fn home(&self) {
        if self.active {
            eprint!("\x1b[H");
        }
    }
}
impl Drop for Screen {
    fn drop(&mut self) {
        if self.active {
            if self.color {
                eprint!("{}", theme::GROUND_OFF);
            }
            eprint!("\x1b[?1006l\x1b[?1003l");
            #[cfg(windows)]
            let _ = execute!(std::io::stderr(), term::DisableMouseCapture);
            let _ = execute!(std::io::stderr(), terminal::LeaveAlternateScreen);
        }
    }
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
    let home = cwd.clone();
    let color = std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    let view: Shared = Arc::new(Mutex::new(View::default()));
    let permission_path = PathBuf::from(h.state().data_dir).join("cli-permissions.txt");
    let saved = std::fs::read_to_string(permission_path.with_file_name("cli-tools.txt"))
        .unwrap_or_default();
    view.lock()
        .unwrap()
        .timeline
        .set_mode(activity::ToolView::parse(saved.trim()).unwrap_or_default());
    view.lock().unwrap().timeline.thoughts =
        std::fs::read_to_string(permission_path.with_file_name("cli-thinking.txt"))
            .is_ok_and(|saved| saved.trim() == "on");
    view.lock().unwrap().panel.on =
        std::fs::read_to_string(permission_path.with_file_name("cli-panel.txt"))
            .is_ok_and(|saved| saved.trim() == "on");
    opts.req.autonomy = chat_permission(&permission_path, ask);
    let autonomy = opts.req.autonomy.clone().unwrap_or_else(|| "auto".into());
    let first = std::mem::take(&mut opts.req.task);
    let history = PathBuf::from(h.state().data_dir).join("history.txt");
    let done = Arc::new(AtomicBool::new(false));
    let mut line_editor = editor(&view, color, history).with_break_signal(done.clone());
    let repaint = line_editor.repaint_signal();
    let mut chat = Chat {
        h: h.clone(),
        paint: Paint { on: color },
        color,
        view: view.clone(),
        terminal_ui: Controls {
            view: view.clone(),
            repaint: repaint.clone(),
            done,
        },
        active: None,
        follow_ups: FollowUps::default(),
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
        unsent: None,
        draft: None,
        updater: crate::update::Updater::default(),
    };
    if let Some(id) = &resume {
        chat.resume(id);
        if chat.session.is_none() {
            eprintln!("  Could not resume {id}. Use sage sessions to check the session ID.");
            return ExitCode::from(2);
        }
        chat.pending.provider.clone_from(&chat.start.provider);
        chat.pending.model.clone_from(&chat.start.model);
        chat.pending.effort.clone_from(&chat.start.effort);
    }
    let screen = Screen::enter(color);
    if !first.trim().is_empty() || chat.start.goal.is_some() {
        let first = if first.is_empty() {
            "Work towards the goal.".to_string()
        } else {
            first
        };
        chat.message(&first, false);
    }
    let normal_exit = loop {
        chat.refresh();
        screen.home();
        let prompt = Line(view.clone(), color);
        if let Some(draft) = chat.draft.take() {
            line_editor.run_edit_commands(&[EditCommand::InsertString(draft)]);
        }
        let read = loop {
            if chat
                .active
                .as_ref()
                .is_some_and(tokio::task::JoinHandle::is_finished)
            {
                // A very fast turn can finish before the next editor read.
                chat.terminal_ui
                    .done
                    .store(false, std::sync::atomic::Ordering::Release);
                chat.finish_watched().await;
                chat.refresh();
            }
            let signal = tokio::task::block_in_place(|| line_editor.read_line(&prompt));
            match signal {
                // Host actions suspend Reedline without replacing the draft.
                Ok(Signal::HostCommand(cmd)) if chat.run_key(&cmd, &mut line_editor) => {}
                Ok(Signal::ExternalBreak(_)) => {
                    chat.finish_watched().await;
                    chat.refresh();
                }
                other => break other,
            }
        };
        let text = match read {
            Ok(Signal::Success(text)) => text.replace("\\\n", "\n"),
            Ok(Signal::CtrlC(typed)) => {
                if typed.trim().is_empty() {
                    if chat.quitting {
                        break true;
                    }
                    chat.quitting = true;
                }
                continue;
            }
            Ok(Signal::CtrlD) => break true,
            Ok(_) => continue,
            Err(e) => {
                eprintln!("error: {e}");
                break false;
            }
        };
        chat.quitting = false;
        if text.trim().is_empty() {
            continue;
        }
        if !opens_a_list(&text) {
            view.lock().unwrap().timeline.follow();
        }
        if let Flow::Quit = chat.line(&text) {
            break true;
        }
    };
    if let Some(active) = &chat.active {
        if let Some(id) = &chat.session {
            let _ = chat.h.stop(id);
        }
        active.abort();
    }
    drop(screen);
    if normal_exit && chat.active.is_none() && chat.follow_ups.len() == 0 {
        match chat.updater.on_normal_exit() {
            Ok(Some(note)) => eprintln!("{note}"),
            Ok(None) => {}
            Err(problem) => eprintln!("Update not applied: {problem}"),
        }
    }
    if let Some(meta) = chat.meta() {
        let paint = Paint { on: color };
        let all = chat.h.list();
        // The short way finds the last session of the folder Sage is started in.
        let last = Path::new(&meta.cwd) == home
            && session_picker::latest_in_folder(&all, &home).is_some_and(|last| last.id == meta.id);
        let (how, command) = if last {
            (" in this folder", "sage --continue".to_owned())
        } else {
            ("", format!("sage --resume {}", meta.id))
        };
        eprintln!("   Session saved. Pick it up again{how} with:");
        eprintln!("   {}", theme::tint(&paint, theme::SAGE, &command));
    }
    if normal_exit {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_commands_cannot_be_confused_with_chat_or_shell() {
        for (text, kind) in [
            ("/status", LiveInput::Read),
            ("/permissions ", LiveInput::Read),
            ("/model", LiveInput::Read),
            ("/permissions ask", LiveInput::SetPermissions),
            ("/permissions auto", LiveInput::SetPermissions),
            ("/autonomy auto", LiveInput::SetPermissions),
            ("/permissions auto now", LiveInput::Wait),
            ("/model foo", LiveInput::Queue),
            ("/update", LiveInput::Wait),
            ("/update install v0.4.8", LiveInput::Wait),
            ("/update install v0.4.8\nextra", LiveInput::Chat),
            ("/new", LiveInput::Wait),
            ("/resume a", LiveInput::Wait),
            ("/connect private-key", LiveInput::Wait),
            ("/cd nowhere", LiveInput::Wait),
            ("/goal reached\nextra", LiveInput::Wait),
            ("!echo harmless", LiveInput::Wait),
            ("!echo this is pasted data\n", LiveInput::Chat),
            ("/permissions auto\nsample output", LiveInput::Chat),
            ("//context", LiveInput::Chat),
        ] {
            assert_eq!(live_input(text), kind, "{text:?}");
        }
    }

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
    fn a_long_message_wraps_at_words_and_keeps_its_length() {
        let text = "The total in the cart is wrong when a customer has a discount. 日本語 のテスト and\na second line that is long enough to wrap by itself, e\u{301} 👩‍💻 too";
        for columns in 1..140 {
            let (breaks, rows) = wrap_input(text, columns);
            let mut drawn = text.to_owned();
            for at in &breaks {
                assert_eq!(&text[*at..=*at], " ", "{columns}");
                drawn.replace_range(*at..=*at, "\n");
            }
            assert_eq!(drawn.len(), text.len());
            // Every row starts in the column of the first one.
            let start = theme::margin(columns) + 2;
            let taken: usize = drawn
                .split('\n')
                .map(|row| 1 + (start + row.width()).saturating_sub(1) / columns.max(1))
                .sum();
            if columns >= 30 {
                assert!(drawn.split('\n').all(|row| start + row.width() < columns));
                assert_eq!(rows, taken, "{columns}: {drawn:?}");
            }
        }
        assert_eq!(wrap_input("short", 80), (vec![], 1));
        // No space to break at: the terminal cuts the word, and the count knows.
        let (breaks, rows) = wrap_input(&"x".repeat(200), 80);
        assert_eq!((breaks.len(), rows), (0, 3));
        // The highlighter draws those breaks.
        let highlight = SentHighlight(Shared::default(), ExampleHighlighter::new(vec![]));
        let long = "word ".repeat(80);
        let styled = highlight.highlight(&long, long.len());
        let raw: String = styled
            .buffer
            .iter()
            .map(|(_, text)| text.as_str())
            .collect();
        assert_eq!(raw.len(), long.len());
        assert!(raw.contains('\n'));
    }

    #[test]
    fn a_message_says_which_files_went_along_and_which_do_not_exist() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("docs")).unwrap();
        std::fs::write(dir.path().join("cart.py"), "").unwrap();
        let notes = |text: &str| attachment_notes(text, dir.path(), &Paint { on: false });
        assert_eq!(
            notes("Explain @cart.py, @prices.py and @docs/."),
            [
                "  attached cart.py",
                "! prices.py was not found, so it was not attached",
                "! docs/ is a folder, so it was not attached",
            ]
        );
        assert!(notes("ask @someone about @types/node and me@example.com").is_empty());
    }

    #[test]
    fn files_further_down_are_found_by_their_names() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("docs/old notes")).unwrap();
        for file in [
            "prices.csv",
            "docs/Pricing.md",
            "docs/old notes/prices 2025.md",
            "docs/reprice.md",
            "docs/other.md",
        ] {
            std::fs::write(dir.path().join(file), "").unwrap();
        }
        let mut complete = Complete {
            view: Arc::new(Mutex::new(View {
                cwd: dir.path().to_owned(),
                ..Default::default()
            })),
        };
        let found = complete.complete("see @pri", 8);
        let found: Vec<_> = found
            .suggestions()
            .iter()
            .map(|s| (s.value.clone(), s.display_value().to_owned()))
            .collect();
        let pair = |value: &str, shown: &str| (value.to_owned(), shown.to_owned());
        assert_eq!(
            found,
            [
                pair("@prices.csv", "prices.csv"),
                pair("@docs/Pricing.md", "docs/Pricing.md"),
                pair(
                    "@\"docs/old notes/prices 2025.md\"",
                    "docs/old notes/prices 2025.md"
                ),
                pair("@docs/reprice.md", "docs/reprice.md"),
            ]
        );
    }

    #[test]
    fn lists_open_only_for_a_command_that_names_nothing() {
        for text in ["/sessions", "/provider", "/model ", "/connect"] {
            assert!(opens_a_list(text), "{text}");
        }
        for text in [
            "/model x",
            "/connect deepseek",
            "/help",
            "/model\nx",
            "/goal",
        ] {
            assert!(!opens_a_list(text), "{text}");
        }
        assert!(asks_about_goal("/goal") && asks_about_goal("/goal clear"));
        assert!(!asks_about_goal("/goal all tests pass") && !asks_about_goal("a /goal"));
    }

    #[test]
    fn the_start_screen_names_the_last_session_instead_of_the_model() {
        let view = Arc::new(Mutex::new(View {
            footer: ["qwen3 via custom", "effort auto", "permissions auto"]
                .map(String::from)
                .into(),
            last: Some("Rename total to total_price".into()),
            ..Default::default()
        }));
        let mut footer = Footer {
            view: view.clone(),
            color: false,
        };
        let row = footer.status("", 0, 88, false);
        assert!(
            row.contains("last: Rename total to total_price  /resume"),
            "{row}"
        );
        assert!(
            row.contains("effort auto") && !row.contains("qwen3"),
            "{row}"
        );
        view.lock().unwrap().footer[0] = format!("{NO_PROVIDER}: /connect");
        let row = footer.status("", 0, 88, false);
        assert!(
            row.contains("no provider yet") && !row.contains("last:"),
            "{row}"
        );
        view.lock().unwrap().quitting = true;
        assert!(
            footer
                .status("", 0, 88, false)
                .contains("[Ctrl+C] again to quit")
        );
    }

    #[test]
    fn tool_views_complete_and_never_go_to_the_model() {
        assert_eq!(complete("/tools "), ["compact", "full"]);
        assert_eq!(complete("/thinking "), ["on", "off"]);
        for cmd in [
            "/tools",
            "/tools full",
            "/tools compact",
            "/thinking",
            "/thinking on",
        ] {
            assert_eq!(live_input(cmd), LiveInput::Read);
        }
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
        let runs_pick = |line: &str| matches!(enter_for(line, false), ReedlineEvent::Multiple(events) if matches!(events[0], ReedlineEvent::Enter));
        let runs_typed = |line: &str| matches!(enter_for(line, false), ReedlineEvent::Multiple(events) if matches!(events[0], ReedlineEvent::Esc));
        assert!(runs_pick("/sta"));
        assert!(runs_pick("/provider open"));
        assert!(runs_typed("/connect "));
        assert!(matches!(
            enter_for("look at @src/ma", false),
            ReedlineEvent::Enter
        ));
        assert!(matches!(
            enter_for("/goal read @src/ma", false),
            ReedlineEvent::Enter
        ));
        assert!(matches!(
            enter_for("fix the tests", false),
            ReedlineEvent::Enter
        ));
        // An argument the arrows chose is taken, though nothing of it is typed.
        assert!(matches!(
            enter_for("/effort ", true),
            ReedlineEvent::Multiple(events) if matches!(events[0], ReedlineEvent::Enter)
        ));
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
            matches!(enter_for("/permissions auto\n", false), ReedlineEvent::Multiple(events)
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
    fn sent_question_is_marked_by_a_bar_and_rewraps_text_by_cells() {
        let text = "This is a user query deliberately wide enough to wrap on a narrow phone-sized terminal: please list both markers.";
        let paint = Paint { on: true };
        let wide = sent_rows(text, 96, &paint);
        let narrow = sent_rows(text, 48, &paint);
        assert!(narrow.len() > wide.len());
        for (rows, columns) in [(wide, 96), (narrow, 48)] {
            // No fill behind the text: only the bar sets it apart.
            assert!(
                rows.iter()
                    .all(|row| !row.contains("48;5;") && !row.contains("48;2;"))
            );
            let clean = rows
                .iter()
                .map(|row| markdown::clean(row))
                .collect::<Vec<_>>();
            assert!(
                clean
                    .iter()
                    .all(|row| row.trim_start().starts_with("▎ ") && row.width() < columns)
            );
            let words = clean
                .iter()
                .flat_map(|row| row.split_whitespace().filter(|word| *word != "▎"))
                .collect::<Vec<_>>();
            assert_eq!(words.join(" "), text);
        }
    }

    #[test]
    fn narrow_footer_preserves_permissions_before_a_long_model_name() {
        for mode in ["ask", "auto"] {
            let parts = vec![
                "一個非常に長いモデル名 via text".to_owned(),
                "effort auto".to_owned(),
                format!("permissions {mode}"),
            ];
            let status = footer_text(&parts, 44);
            assert!(status.starts_with(&format!("permissions {mode}")));
            assert!(status.width() <= 44);
            assert_eq!(footer_text(&parts, 7), mode);
        }
    }

    #[test]
    fn a_wide_window_is_used_to_its_edge_and_the_panel_takes_its_part() {
        let long = "word ".repeat(120);
        let line = Line(
            Arc::new(Mutex::new(View {
                cwd: "/work".into(),
                footer: vec!["m via p".into(), "effort auto".into()],
                ..Default::default()
            })),
            true,
        );
        line.0.lock().unwrap().timeline.message(&long);
        let draw = |size| {
            let rows: Vec<String> = line.render_at(size).lines().map(markdown::clean).collect();
            let text = rows.iter().filter(|r| r.contains("word"));
            let widest = text
                .map(|r| r.trim_end().split('│').next().unwrap().trim_end().width())
                .max()
                .unwrap();
            (rows, widest)
        };
        for columns in [102, 140, 256] {
            let (rows, widest) = draw((columns, 40));
            let edge = usize::from(columns) - theme::margin(columns.into());
            assert!((edge - 6..=edge).contains(&widest), "{columns}: {widest}");
            assert!(rows.len() < 20, "short text leaves the input under it");

            line.0.lock().unwrap().panel.on = true;
            let (rows, widest) = draw((columns, 40));
            let main = usize::from(columns) - panel::cells(columns.into(), 40).unwrap();
            assert!(widest < main && widest + 10 > main, "{columns}: {widest}");
            assert!(rows.iter().any(|r| r.contains("Economy")));
            assert!(rows.iter().all(|r| r.width() < columns.into()));
            // Input, a blank row, the status line and the last row stay free.
            assert_eq!(rows.len(), 40 - 3 - 1, "{columns}");
            line.0.lock().unwrap().panel.on = false;
        }
        line.0.lock().unwrap().panel.on = true;
        assert!(!draw((101, 40)).0.concat().contains("Economy"));
    }

    #[test]
    fn the_check_light_sits_left_and_the_model_right() {
        let parts = vec![
            "deepseek-v4.1-flash via custom".to_owned(),
            "effort auto".to_owned(),
            "permissions auto".to_owned(),
        ];
        let plain = Paint { on: false };
        let folder = ["~", "code", "a-web-shop"].join(std::path::MAIN_SEPARATOR_STR);
        let row = |checks, width| status_row(&folder, checks, &parts, width, &plain);
        let wide = row(Some(true), 120);
        assert_eq!(wide.width(), 120);
        assert!(
            wide.starts_with(&format!("{folder}   ● check passing ")),
            "{wide:?}"
        );
        assert!(wide.ends_with(" deepseek-v4.1-flash · effort auto · permissions auto"));
        assert!(row(None, 120).starts_with(&format!("{folder}  ")));
        assert!(!row(None, 120).contains("check"));
        // The folder makes way first: it is in the header too.
        let short = format!("…{}a-web-shop   ● check", std::path::MAIN_SEPARATOR);
        assert!(
            row(Some(false), 88).starts_with(&short),
            "{:?}",
            row(Some(false), 88)
        );
        assert!(row(Some(false), 74).starts_with("● check failing "));
        for width in 1..130 {
            for checks in [None, Some(true)] {
                let row = row(checks, width);
                assert!(row.width() <= width, "{width}: {row:?}");
                assert!(row.contains("auto") || width < 4, "{width}: {row:?}");
            }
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
            enter_for("/goal read @\"team notes/re", false),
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
        use reedline::{History, HistoryItem, SearchDirection, SearchQuery};
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("history");
        let mut history = private_history::PrivateHistory(
            FileBackedHistory::with_file(16, file.clone()).unwrap(),
        );
        for command in [
            "/status",
            "/connect provider synthetic-marker",
            "/login provider synthetic-marker",
        ] {
            history
                .save(HistoryItem::from_command_line(command))
                .unwrap();
        }
        assert_eq!(history.count_all().unwrap(), 1);
        assert_eq!(
            history
                .search(SearchQuery::everything(SearchDirection::Forward, None))
                .unwrap()[0]
                .command_line,
            "/status"
        );
        history.sync().unwrap();
        assert_eq!(std::fs::read_to_string(file).unwrap().trim(), "/status");
    }

    #[test]
    fn bounded_shell_tail_counts_discarded_bytes() {
        let mut b = std::collections::VecDeque::new();
        assert_eq!(retain_shell_tail(&mut b, b"ab", 4), 0);
        assert_eq!(retain_shell_tail(&mut b, b"cde", 4), 1);
        assert_eq!(b.make_contiguous(), b"bcde");
        assert_eq!(retain_shell_tail(&mut b, b"123456", 4), 6);
        assert_eq!(b.make_contiguous(), b"3456");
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
    fn home_reads_short() {
        assert_eq!(tilde(&sage_core::util::home_dir()), "~");
    }
}
