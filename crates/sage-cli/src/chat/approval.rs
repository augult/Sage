//! Compact, reversible disclosure for approval requests. Only the harness can decide them.
use super::{Paint, hint_keys, markdown};
use sage_core::{
    events::{Event, EventKind},
    provider::ToolCall,
    repair,
};
use unicode_width::UnicodeWidthStr;

/// Use the same normalized arguments the executor uses, not the ellipsized event summary.
/// Match the index as well as the id: providers sometimes reuse call ids in a batch.
pub(super) fn operation(before: &[Event], turn: u32, tool: &str, summary: &str) -> String {
    let args = (|| {
        let start = before.iter().rev().find_map(|e| match &e.kind {
            EventKind::StepStart {
                turn: t,
                idx,
                call_id,
                tool: name,
                ..
            } if *t == turn => Some((*idx, call_id, name)),
            _ => None,
        })?;
        if start.2 != tool {
            return None;
        }
        let call = before
            .iter()
            .rev()
            .find_map(|e| match &e.kind {
                EventKind::Model { turn: t, calls, .. } if *t == turn => Some(calls),
                _ => None,
            })?
            .get(start.0 as usize)?;
        if call.id != *start.1 {
            return None;
        }
        let raw = ToolCall {
            id: call.id.clone(),
            name: call.name.clone(),
            arguments: call.arguments.clone(),
        };
        let parsed = repair::parse_calls(&[raw]).0.pop()?;
        (parsed.error.is_none() && parsed.tool?.name() == tool).then_some(parsed.args)
    })();
    let Some(map) = args.as_ref().and_then(|v| v.as_object()) else {
        return format!("Recorded summary only: {}", safe_text(summary));
    };
    let mut fields = Vec::new();
    for (k, v) in map {
        let value = match v.as_str() {
            Some(s) => safe_text(s),
            None => safe_text(&v.to_string()),
        };
        fields.push(format!("{}: {value}", safe_text(k)));
    }
    fields.join("\n")
}

/// Do not replay control sequences from commands as terminal instructions.
fn safe_text(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if (c.is_control() && c != '\n')
            || matches!(c, '\u{061c}'|'\u{200e}'|'\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
        {
            out.extend(c.escape_default());
        } else {
            out.push(c);
        }
    }
    out
}

pub(super) struct Approval {
    pub id: u64,
    pub open: bool,
    pub page: usize,
    label: String,
    reason: String,
    operation: String,
    cache: Option<(usize, Vec<String>)>,
}

impl Approval {
    pub fn new(id: u64, tool: &str, summary: &str, reason: &str, operation: String) -> Self {
        let preview = summary.lines().next().unwrap_or("").trim();
        let label = if tool == "shell" {
            let program = preview.split_whitespace().next().unwrap_or("");
            format!("Shell · {program}")
        } else {
            format!("{tool} · {preview}")
        };
        let reason = match reason {
            "this step changes the workspace" => "May change the workspace",
            "this step runs a command, and again after every change" => {
                "Runs now and after every change"
            }
            other => other,
        };
        Self {
            id,
            open: false,
            page: 0,
            label: safe_text(&label),
            reason: safe_text(reason),
            operation,
            cache: None,
        }
    }

    pub fn render(&mut self, width: usize, available: usize, p: &Paint) -> Vec<String> {
        let inner = width.saturating_sub(5).max(1);
        let mut lines = vec![p.yellow(&format!(
            "  ? {}",
            markdown::clip(&self.label, inner.saturating_sub(2))
        ))];
        // Never clip a safety warning to make room for a cosmetic shortcut or command preview.
        lines.extend(
            markdown::literal(&self.reason, inner)
                .iter()
                .map(|s| p.yellow(&format!("    {s}"))),
        );
        let controls = if self.open {
            "Ctrl+O close · F5 allow · F6 deny"
        } else {
            "Ctrl+O inspect · F5 allow · F6 deny"
        };
        if self.open {
            let cache = self.cache.get_or_insert_with(|| (0, vec![]));
            if cache.0 != inner {
                *cache = (inner, fixed_rows(&self.operation, inner));
            }
            let rows = &cache.1;
            let per_page = available.saturating_sub(lines.len() + 2).clamp(1, 8);
            let pages = rows.len().div_ceil(per_page).max(1);
            self.page = self.page.min(pages - 1);
            for row in rows.iter().skip(self.page * per_page).take(per_page) {
                lines.push(format!("    {row}"));
            }
            if pages > 1 {
                lines.push(p.dim(&format!("    {}/{} · PgUp/PgDn", self.page + 1, pages)));
            }
        }
        use hint_keys::Key;
        if let Some(hints) =
            hint_keys::marked(controls, &[Key::CtrlO, Key::F5, Key::F6], inner, p.on, "2")
        {
            lines.push(format!("  {hints}"));
        } else {
            lines.extend(
                markdown::literal(controls, inner)
                    .iter()
                    .map(|s| p.dim(&format!("  {s}"))),
            );
        }
        lines
    }
}

// Fixed columns, not word wrapping: spaces and indentation in the command are data.
pub(super) fn fixed_rows(text: &str, width: usize) -> Vec<String> {
    use unicode_segmentation::UnicodeSegmentation;
    let mut rows = vec![];
    for line in text.split('\n') {
        let mut row = String::new();
        let mut used = 0;
        for g in line.graphemes(true) {
            let w = g.width();
            if used + w > width && !row.is_empty() {
                rows.push(std::mem::take(&mut row));
                used = 0;
            }
            row.push_str(g);
            used += w;
        }
        rows.push(row);
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn disclosure_starts_closed_and_shows_all_of_a_warning_at_narrow_width() {
        let reason = "Warning with several words that cannot fit on one narrow line.";
        let mut a = Approval::new(
            1,
            "shell",
            "pwsh -Command preview",
            reason,
            "cmd: private-to-inspector".into(),
        );
        let p = Paint { on: false };
        let lines = a.render(32, 12, &p);
        assert!(lines.iter().all(|l| l.width() < 32));
        let compact = lines.iter().map(|l| l.trim()).collect::<Vec<_>>().join(" ");
        assert!(compact.contains(reason));
        assert!(compact.contains("Ctrl+O inspect") && !compact.contains("private-to-inspector"));
        a.open = true;
        assert!(
            a.render(80, 12, &p)
                .join("\n")
                .contains("cmd: private-to-inspector")
        );
    }

    #[test]
    fn literal_controls_and_column_wrap_preserve_the_inspected_command() {
        let text = safe_text("echo  漢字\n  a\tb\r\u{1b}x\u{202e}");
        assert!(!text.contains(['\r', '\t', '\u{1b}', '\u{202e}']));
        assert!(text.contains("\\t") && text.contains("\\r") && text.contains("\\u{202e}"));
        assert_eq!(
            fixed_rows(" ab  cd\n  漢字", 4),
            [" ab ", " cd", "  漢", "字"]
        );
    }
}
