//! Light colouring for code in an answer: keywords, text in quotes and
//! comments. It reads no grammar, so it never needs to know a language to show it.
use super::theme::{self, Tone};
use super::{Paint, markdown};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const KEYWORDS: &[&str] = &[
    "abstract",
    "and",
    "as",
    "async",
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "def",
    "default",
    "defer",
    "del",
    "do",
    "elif",
    "else",
    "enum",
    "except",
    "export",
    "extends",
    "false",
    "finally",
    "fn",
    "for",
    "from",
    "func",
    "function",
    "go",
    "if",
    "impl",
    "implements",
    "import",
    "in",
    "interface",
    "is",
    "lambda",
    "let",
    "local",
    "loop",
    "match",
    "mod",
    "mut",
    "namespace",
    "new",
    "nil",
    "None",
    "not",
    "null",
    "or",
    "package",
    "pass",
    "private",
    "protected",
    "pub",
    "public",
    "raise",
    "return",
    "self",
    "static",
    "struct",
    "super",
    "switch",
    "then",
    "this",
    "throw",
    "trait",
    "true",
    "True",
    "False",
    "try",
    "type",
    "use",
    "using",
    "var",
    "void",
    "where",
    "while",
    "with",
    "yield",
];
const SQL: &[&str] = &[
    "alter", "and", "as", "by", "create", "delete", "from", "group", "having", "in", "index",
    "insert", "into", "join", "left", "limit", "not", "null", "on", "or", "order", "primary",
    "select", "set", "table", "update", "values", "where",
];

/// How a language writes what is coloured.
struct Rules {
    keywords: &'static [&'static str],
    any_case: bool,
    line_comment: Option<&'static str>,
    block_comments: bool,
    triple_quotes: bool,
    /// Whether `'` starts text. In Rust and in plain prose it does not.
    single_quotes: bool,
}

fn rules(language: &str) -> Option<Rules> {
    let c_like = Rules {
        keywords: KEYWORDS,
        any_case: false,
        line_comment: Some("//"),
        block_comments: true,
        triple_quotes: false,
        single_quotes: true,
    };
    let script = Rules {
        keywords: KEYWORDS,
        any_case: false,
        line_comment: Some("#"),
        block_comments: false,
        triple_quotes: false,
        single_quotes: true,
    };
    Some(match language {
        "python" | "py" | "python3" => Rules {
            triple_quotes: true,
            ..script
        },
        "ruby" | "rb" | "elixir" | "ex" | "r" | "perl" => script,
        "bash" | "sh" | "shell" | "zsh" | "powershell" | "pwsh" | "ps1" | "yaml" | "yml"
        | "toml" | "ini" | "dockerfile" | "make" | "makefile" => Rules {
            // Their words are arguments and values more often than keywords.
            keywords: &[],
            ..script
        },
        "json" | "jsonc" | "json5" => Rules {
            keywords: &["true", "false", "null"],
            ..c_like
        },
        "rust" | "rs" => Rules {
            single_quotes: false,
            ..c_like
        },
        "sql" => Rules {
            keywords: SQL,
            any_case: true,
            line_comment: Some("--"),
            ..c_like
        },
        "lua" | "haskell" | "hs" => Rules {
            line_comment: Some("--"),
            block_comments: false,
            ..c_like
        },
        "css" | "scss" => Rules {
            keywords: &[],
            line_comment: None,
            ..c_like
        },
        "c" | "h" | "cpp" | "c++" | "cc" | "cs" | "csharp" | "java" | "kotlin" | "kt" | "go"
        | "javascript" | "js" | "jsx" | "mjs" | "typescript" | "ts" | "tsx" | "swift" | "php"
        | "scala" | "dart" | "zig" => c_like,
        _ => return None,
    })
}

/// What a line begins inside of.
#[derive(Clone, Copy, PartialEq)]
enum Inside {
    Code,
    Comment,
    Text(&'static str),
}

/// The colour of every byte range of one line, in order and without gaps.
fn spans(line: &str, rules: &Rules, inside: &mut Inside) -> Vec<(Tone, usize)> {
    let mut out: Vec<(Tone, usize)> = Vec::new();
    let mut push = |tone: Tone, end: usize| match out.last_mut() {
        Some((last, to)) if *last == tone => *to = end,
        _ => out.push((tone, end)),
    };
    let mut at = 0;
    while at < line.len() {
        let rest = &line[at..];
        match *inside {
            Inside::Comment => {
                let end = rest.find("*/").map(|i| i + 2);
                at += end.unwrap_or(rest.len());
                push(theme::MUTED, at);
                if end.is_some() {
                    *inside = Inside::Code;
                }
                continue;
            }
            Inside::Text(quote) => {
                let end = rest.find(quote).map(|i| i + quote.len());
                at += end.unwrap_or(rest.len());
                push(theme::SAND, at);
                if end.is_some() {
                    *inside = Inside::Code;
                }
                continue;
            }
            Inside::Code => {}
        }
        if let Some(mark) = rules.line_comment
            && rest.starts_with(mark)
            // `$#` and `a#b` are no comments in a shell.
            && (mark != "#" || at == 0 || line[..at].ends_with(char::is_whitespace))
        {
            push(theme::MUTED, line.len());
            break;
        }
        if rules.block_comments && rest.starts_with("/*") {
            *inside = Inside::Comment;
            at += 2;
            push(theme::MUTED, at);
            continue;
        }
        if rules.triple_quotes
            && let Some(quote) = ["\"\"\"", "'''"].into_iter().find(|q| rest.starts_with(q))
        {
            *inside = Inside::Text(quote);
            at += 3;
            push(theme::SAND, at);
            continue;
        }
        let first = rest.chars().next().unwrap_or_default();
        if first == '"' || first == '`' || (first == '\'' && rules.single_quotes) {
            let mut escaped = false;
            let end = rest.char_indices().skip(1).find(|&(_, c)| {
                let ends = c == first && !escaped;
                escaped = c == '\\' && !escaped;
                ends
            });
            // A quote that never closes is just a quote.
            let (tone, length) = match end {
                Some((i, _)) => (theme::SAND, i + 1),
                None => (theme::BODY, 1),
            };
            at += length;
            push(tone, at);
            continue;
        }
        let word = rest
            .find(|c: char| !c.is_alphanumeric() && c != '_')
            .unwrap_or(rest.len());
        if word > 0 {
            let text = &rest[..word];
            let known = if rules.any_case {
                rules.keywords.contains(&text.to_ascii_lowercase().as_str())
            } else {
                rules.keywords.contains(&text)
            };
            at += word;
            push(if known { theme::SAGE } else { theme::BODY }, at);
        } else {
            at += first.len_utf8();
            push(theme::BODY, at);
        }
    }
    out
}

/// Byte ranges of one line of code for rows `width` cells wide. A row breaks
/// after a space where it can, and later rows start `further` cells more to the
/// right than the first one does.
pub(super) fn wrap(
    line: &str,
    width: usize,
    further: usize,
) -> Vec<(usize, std::ops::Range<usize>)> {
    if line.width() <= width {
        return vec![(0, 0..line.len())];
    }
    let own = line.len() - line.trim_start_matches(' ').len();
    let hang = match own + further {
        hang if further > 0 && hang <= width / 2 => hang,
        _ => 0,
    };
    let mut out = Vec::new();
    let mut from = 0;
    while from < line.len() {
        let indent = if from == 0 { 0 } else { hang };
        let room = width.saturating_sub(indent).max(1);
        let rest = &line[from..];
        let mut end = markdown::clip(rest, room).len();
        if end == 0 {
            end = rest.graphemes(true).next().map_or(rest.len(), str::len);
        }
        if end < rest.len()
            && let Some(space) = rest[..end].rfind(' ')
            && !rest[..space].trim().is_empty()
        {
            end = space + 1;
        }
        out.push((indent, from..from + end));
        from += end;
    }
    out
}

/// A block of code on its own ground, `width` cells wide, with the language in
/// its corner. There is no bar at its side that a copy would take along.
pub(super) fn block(source: &str, language: &str, width: usize, p: &Paint) -> Vec<String> {
    let language = language
        .split([',', ' ', '{'])
        .next()
        .unwrap_or_default()
        .to_lowercase();
    let pad = if width >= 24 { 2 } else { 0 };
    let room = width.saturating_sub(2 * pad).max(1);
    let row = |text: &str| {
        let fill = " ".repeat(width.saturating_sub(pad + markdown::clean(text).width()));
        super::frame::filled(
            &format!("{}{text}{fill}", " ".repeat(pad)),
            theme::CODE_BACK,
        )
    };
    let label = theme::fit(&language, room);
    let label = format!(
        "{}{}",
        " ".repeat(room - label.width()),
        theme::tint(p, theme::DIM, &label)
    );
    let known = rules(&language);
    let mut inside = Inside::Code;
    let mut out = vec![row(&label)];
    for line in source.trim_end_matches('\n').split('\n') {
        let line = line.trim_end();
        let colours = match &known {
            Some(rules) => spans(line, rules, &mut inside),
            None => vec![(theme::BODY, line.len())],
        };
        for (indent, range) in wrap(line, room, 2) {
            let mut text = " ".repeat(indent);
            let mut from = range.start;
            for &(tone, end) in &colours {
                let end = end.min(range.end);
                if end > from {
                    text.push_str(&theme::tint(p, tone, &line[from..end]));
                    from = end;
                }
            }
            out.push(row(&text));
        }
    }
    out.push(row(""));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn painted(source: &str, language: &str) -> String {
        block(source, language, 60, &Paint { on: true }).join("\n")
    }

    #[test]
    fn keywords_quotes_and_comments_get_their_own_colour() {
        let on = |tone: Tone, text: &str| theme::tint(&Paint { on: true }, tone, text);
        let ground = format!("\x1b[0m\x1b[{}m", theme::CODE_BACK.bg());
        let of = |tone: Tone, text: &str| on(tone, text).replace("\x1b[0m", &ground);
        let python = painted(
            "def total(x):\n    \"\"\"Add\n    for all.\"\"\"\n    return x['a # b']  # done",
            "python",
        );
        for part in [
            of(theme::SAGE, "def"),
            of(theme::SAND, "    for all.\"\"\""),
            of(theme::SAGE, "return"),
            of(theme::SAND, "'a # b'"),
            of(theme::MUTED, "# done"),
        ] {
            assert!(python.contains(&part), "{part:?} in {python:?}");
        }
        // A lifetime is no text, and a word in an unknown language no keyword.
        assert!(!painted("fn a<'a>(x: &'a str) {}", "rust").contains(&theme::SAND.fg()));
        assert!(!painted("if we return for more", "text").contains(&theme::SAGE.fg()));
    }

    #[test]
    fn no_letter_is_lost_and_every_row_is_as_wide_as_the_block() {
        let source = "    let 名前 = \"日本語 and a longer text that has to go on\"; /* x\n y */ aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        for width in 2..90 {
            for language in ["rust", ""] {
                let rows = block(source, language, width, &Paint { on: true });
                let clean: Vec<_> = rows.iter().map(|row| markdown::clean(row)).collect();
                if width >= 4 {
                    assert!(
                        clean.iter().all(|row| row.width() == width),
                        "{width} {clean:?}"
                    );
                }
                let letters = |text: &str| -> String {
                    text.chars().filter(|c| !c.is_whitespace()).collect()
                };
                assert_eq!(letters(&clean[1..].concat()), letters(source), "{width}");
            }
        }
    }
}
