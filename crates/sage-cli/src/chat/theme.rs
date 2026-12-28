//! The look of the chat screen: its colours and its margins, in one place.
use super::Paint;
use std::sync::OnceLock;
use unicode_width::UnicodeWidthStr;

/// A colour, with the nearest entry of the 256-colour palette for terminals
/// without true colour.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Tone {
    rgb: (u8, u8, u8),
    index: u8,
}

const fn tone(r: u8, g: u8, b: u8, index: u8) -> Tone {
    Tone {
        rgb: (r, g, b),
        index,
    }
}

// Ink, the brightest text, is the terminal's own foreground: see [`GROUND`].
pub(super) const BODY: Tone = tone(196, 198, 202, 251);
pub(super) const MUTED: Tone = tone(138, 142, 149, 245);
pub(super) const DIM: Tone = tone(102, 106, 114, 242);
pub(super) const LINE: Tone = tone(58, 61, 67, 237);
pub(super) const SAGE: Tone = tone(135, 175, 135, 108);
pub(super) const AMBER: Tone = tone(227, 168, 92, 179);
pub(super) const RED: Tone = tone(224, 108, 117, 168);
pub(super) const MARK: Tone = tone(246, 205, 145, 222);
pub(super) const MARK_BACK: Tone = tone(67, 50, 26, 58);
pub(super) const HOVER_BACK: Tone = tone(33, 35, 40, 235);
/// Behind code in an answer.
pub(super) const CODE_BACK: Tone = tone(25, 27, 31, 234);
/// Text in quotes, in code.
pub(super) const SAND: Tone = tone(183, 169, 138, 180);
pub(super) const SAGE_BACK: Tone = tone(37, 49, 40, 236);

/// Set the window's ink, ground and cursor while the chat is open.
pub(super) const GROUND: &str = "\x1b]10;#f1f1f2\x1b\\\x1b]11;#111214\x1b\\\x1b]12;#f1f1f2\x1b\\";
/// Give the terminal its own colours and cursor back.
pub(super) const GROUND_OFF: &str = "\x1b]110\x1b\\\x1b]111\x1b\\\x1b]112\x1b\\\x1b[0 q";

pub(super) fn true_colour() -> bool {
    static TRUE_COLOUR: OnceLock<bool> = OnceLock::new();
    *TRUE_COLOUR.get_or_init(|| {
        cfg!(windows)
            || std::env::var_os("WT_SESSION").is_some()
            || std::env::var("COLORTERM").is_ok_and(|v| v == "truecolor" || v == "24bit")
    })
}

impl Tone {
    /// The SGR parameters for text in this colour.
    pub fn fg(self) -> String {
        self.code(38)
    }

    /// The SGR parameters for a background in this colour.
    pub fn bg(self) -> String {
        self.code(48)
    }

    fn code(self, layer: u8) -> String {
        if true_colour() {
            let (r, g, b) = self.rgb;
            format!("{layer};2;{r};{g};{b}")
        } else {
            format!("{layer};5;{}", self.index)
        }
    }

    pub fn color(self) -> nu_ansi_term::Color {
        if true_colour() {
            let (r, g, b) = self.rgb;
            nu_ansi_term::Color::Rgb(r, g, b)
        } else {
            nu_ansi_term::Color::Fixed(self.index)
        }
    }
}

pub(super) fn tint(p: &Paint, tone: Tone, text: &str) -> String {
    if text.is_empty() {
        String::new()
    } else {
        p.wrap(&tone.fg(), text)
    }
}

pub(super) fn strong(p: &Paint, tone: Tone, text: &str) -> String {
    p.wrap(&format!("1;{}", tone.fg()), text)
}

/// Blank cells left of everything, like the padding of a window.
pub(super) fn margin(columns: usize) -> usize {
    match columns {
        60.. => 3,
        30.. => 1,
        _ => 0,
    }
}

pub(super) fn indent(columns: usize) -> String {
    " ".repeat(margin(columns))
}

/// Cells from the left margin to the right one. The last column of the
/// terminal stays free, so that it never wraps a row by itself.
pub(super) fn grid(columns: usize) -> usize {
    let margin = margin(columns);
    let width = if margin == 0 {
        columns.saturating_sub(1)
    } else {
        columns.saturating_sub(2 * margin)
    };
    width.clamp(2, 116)
}

/// `text` cut to `width` cells, with an ellipsis where something is missing.
pub(super) fn fit(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_owned();
    }
    if width == 0 {
        return String::new();
    }
    format!(
        "{}…",
        super::markdown::clip(text, width.saturating_sub(1)).trim_end()
    )
}

/// The same for text that is painted already: cut rather than wrapped, it loses
/// its colours.
pub(super) fn fit_painted(text: &str, width: usize) -> String {
    let plain = super::markdown::clean(text);
    if plain.width() <= width {
        text.to_owned()
    } else {
        fit(&plain, width)
    }
}
