//! Entry summaries.

use sluice_sources::parse::plain_text;

pub const SYSTEM: &str = "You summarise articles for someone deciding whether to read them. Write two to four plain sentences with the key facts or the main argument, keeping the concrete details: names, numbers, prices, dates, versions, places, and a short quote when the wording matters. Use only what the article says: no speculation; if something is unclear, say \"unclear\" rather than guess. No preamble, no headings, no bullet points, no markdown.";

/// Characters of article text sent to the model.
const MAX_CHARS: usize = 12_000;

pub fn prompt(feed: &str, title: &str, content: &str) -> String {
    let text = plain_text(content);
    let body: String = text.chars().take(MAX_CHARS).collect();
    format!("Feed: {feed}\nTitle: {}\n\n{}", title.trim(), body.trim())
}

/// Tidies a model's summary: drops a leading "Summary:" label and quotes.
pub fn clean(reply: &str) -> String {
    let mut s = reply.trim();
    for prefix in ["Summary:", "**Summary:**", "Summary -"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim();
        }
    }
    s.trim_matches('"').trim().to_owned()
}

/// Words of text in an entry, for the automatic-summary threshold.
pub fn word_count(content: &str) -> usize {
    plain_text(content).split_whitespace().count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_labels() {
        assert_eq!(clean("Summary: \"It works.\""), "It works.");
        assert_eq!(clean("Plain."), "Plain.");
        assert!(prompt("F", " T ", "<p>a <b>b</b></p>").ends_with("a b"));
    }
}
