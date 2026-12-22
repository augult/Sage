//! Cheap, local session labels for the interactive CLI. Never asks a model.
pub(crate) const UNTITLED: &str = "Untitled session";

fn greeting(s: &str) -> bool {
    let lower = s
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase();
    matches!(
        lower.as_str(),
        "hi" | "hey"
            | "hello"
            | "hey there"
            | "hi there"
            | "hello there"
            | "hej"
            | "hejsa"
            | "hallo"
            | "godmorgen"
            | "god morgen"
            | "good morning"
            | "good evening"
            | "how are you"
            | "how's it going"
            | "hvordan går det"
            | "hola"
            | "bonjour"
            | "你好"
            | "こんにちは"
            | "👋"
    ) || lower.is_empty()
}

pub(crate) fn suggest(message: &str) -> Option<String> {
    let cleaned = crate::text::clean(message.as_bytes());
    let line = cleaned.lines().find(|line| !greeting(line))?;
    let compact = line.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut text = compact
        .as_str()
        .trim_start_matches(|c: char| "#>* ".contains(c));
    if let Some((end, _)) = text.char_indices().find(|(_, c)| ",.!:;?。！".contains(*c))
        && greeting(&text[..end])
    {
        text = text[end..].trim_start_matches(|c: char| ",.!:;?。！ ".contains(c));
    }
    let lower = text.to_lowercase();
    for prefix in [
        "can you help me ",
        "could you help me ",
        "would you help me ",
        "help me ",
        "can you ",
        "could you ",
        "would you ",
        "will you ",
        "please ",
        "vil du hjælpe med at ",
        "kan du hjælpe med at ",
        "kan du ",
        "vil du ",
    ] {
        if lower.starts_with(prefix)
            // Do not guess through a Unicode case-fold that changed the matched byte count.
            && text.is_char_boundary(prefix.len())
            && text[..prefix.len()].to_lowercase() == prefix
        {
            text = text[prefix.len()..].trim_start();
            break;
        }
    }
    let text = text.trim_matches(|c: char| c.is_whitespace() || ".?!。？！".contains(c));
    if greeting(text) {
        return None;
    }
    let mut label = String::new();
    for (i, word) in text.split_whitespace().enumerate() {
        let n = label.chars().count() + word.chars().count() + usize::from(i != 0);
        if i >= 8 || (!label.is_empty() && n > 54) {
            label.push('…');
            break;
        }
        if i != 0 {
            label.push(' ');
        }
        if n > 54 {
            label.extend(word.chars().take(53));
            label.push('…');
            break;
        }
        label.push_str(word);
    }
    let mut chars = label.chars();
    let first = chars.next()?;
    Some(first.to_uppercase().collect::<String>() + chars.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn waits_for_subject_then_titles_locally() {
        for greeting in [
            "Hey",
            "Hello there!",
            "Hej.",
            "how's it going?",
            "你好",
            "👋",
            " hi\n\n Hej",
        ] {
            assert_eq!(suggest(greeting), None, "{greeting}");
        }
        for (message, title) in [
            (
                "Can you help me fix spacing in the slash menu?",
                "Fix spacing in the slash menu",
            ),
            ("Hej! Tjek GPU-brugen i Sage.", "Tjek GPU-brugen i Sage"),
            (
                "Hi!\n     Fix      the scroll behavior",
                "Fix the scroll behavior",
            ),
            ("Compare RTX 3060 VRAM use", "Compare RTX 3060 VRAM use"),
            ("42", "42"),
            ("检查会话菜单布局", "检查会话菜单布局"),
        ] {
            assert_eq!(suggest(message).as_deref(), Some(title));
        }
        let long = suggest(
            "check this surprisingly long list of unrelated text that should not be copied in full",
        )
        .unwrap();
        assert!(long.chars().count() <= 55);
        assert!(long.ends_with('…'));
    }
}
