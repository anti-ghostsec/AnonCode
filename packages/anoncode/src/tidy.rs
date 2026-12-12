//! Some models (DeepSeek through some providers) sometimes write a tool
//! call as plain text in their own markup, such as
//! `<｜DSML｜ calls> <｜DSML｜ invoke name="write"> ...`, instead of making
//! the call. The call never runs and the markup is noise, so the chat view
//! leaves it out. The `tidy` plugin does the same for what the model is
//! sent back.

const OPEN: &[&str] = &["<｜DSML｜", "<｜tool▁calls▁begin｜", "<｜tool▁call▁begin｜"];
const CLOSE: &[&str] = &["</｜DSML｜", "<｜tool▁calls▁end｜>"];
const STRAY: &[&str] = &["<｜end▁of▁sentence｜>", "<｜tool▁sep｜>", "<｜tool▁call▁end｜>", "<｜tool▁output▁begin｜>", "<｜tool▁output▁end｜>", "<｜tool▁outputs▁begin｜>", "<｜tool▁outputs▁end｜>"];

/// The text without tool calls written out as markup. Borrowed when there
/// is none, which is nearly always.
pub fn tidy(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains("<｜") {
        return text.into();
    }
    let mut out = text.to_string();
    while let Some(start) = OPEN.iter().filter_map(|m| out.find(m)).min() {
        let rest = &out[start..];
        // The block ends at its last closing tag; one cut off runs to the end.
        let end = CLOSE
            .iter()
            .filter_map(|m| rest.rfind(m).map(|i| i + rest[i..].find('>').map_or(rest.len() - i, |j| j + 1)))
            .max()
            .map_or(out.len(), |e| start + e);
        out = format!("{} {}", out[..start].trim_end(), out[end..].trim_start()).trim().to_string();
    }
    for m in STRAY {
        out = out.replace(m, "");
    }
    out.into()
}

/// Short filler lines some models write between steps of their thinking ("Let me run.", "Go.", "OK."): they say
/// nothing, so the shown thinking leaves them out. The stored reply is not changed.
const FILLER: &[&str] = &[
    "go", "ok", "okay", "ok go", "ok run", "run", "run it", "let me run", "lets run", "let me run it", "let me go", "lets go",
    "let me do it", "do it", "done", "right", "alright", "next", "continue", "proceed", "yes", "sure", "hmm", "fine", "good",
];

fn plain(line: &str) -> String {
    line.chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace())
        .collect::<String>()
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Thinking as shown: filler lines left out, and any other line of three words or fewer that comes up three times or
/// more (the same short chatter repeated). Blank lines left behind are collapsed.
pub fn thinking(text: &str) -> String {
    let mut counts = std::collections::HashMap::<String, usize>::new();
    for line in text.lines() {
        *counts.entry(plain(line)).or_default() += 1;
    }
    let mut out: Vec<&str> = Vec::new();
    for line in text.lines() {
        let key = plain(line);
        let words = key.split_whitespace().count();
        let filler = !key.is_empty() && (FILLER.contains(&key.as_str()) || (words <= 3 && counts.get(&key).copied().unwrap_or(0) >= 3));
        if filler || (line.trim().is_empty() && out.last().is_none_or(|last| last.trim().is_empty())) {
            continue;
        }
        out.push(line);
    }
    while out.last().is_some_and(|last| last.trim().is_empty()) {
        out.pop();
    }
    out.join("\n")
}

#[cfg(test)]
mod thinking_tests {
    use super::thinking;

    #[test]
    fn filler_lines_are_left_out() {
        let text = "Let me run.\n\nGo.\n\nThe test fails on line 12, so the parser is wrong.\n\nOK.\n\nLet me run.\n\nGo.\n\nOK run.\n\nFix the loop bound.";
        assert_eq!(thinking(text), "The test fails on line 12, so the parser is wrong.\n\nFix the loop bound.");
    }

    #[test]
    fn real_short_lines_stay() {
        assert_eq!(thinking("Check the cache.\nIt is stale."), "Check the cache.\nIt is stale.");
        assert_eq!(thinking("Go."), "");
    }
}
