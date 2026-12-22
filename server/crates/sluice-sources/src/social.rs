//! Social posts (Mastodon statuses, Bluesky posts, tweets through a Nitter
//! bridge) have no titles. Sluice stores them with an empty title plus the
//! author's avatar and handle; clients show the author and the text.
//! Compatibility clients (Miniflux, Google Reader) need a title, so they get
//! [`title_for_clients`].

use sluice_channels::social_feed;
use sluice_store::NewEntry;

use crate::parse::{ParsedFeed, plain_text};

/// How long a title made from a post's text may be, in characters.
pub const EXCERPT_CHARS: usize = 80;

/// Marks the entries of a plain feed recognised as social posts (see
/// [`sluice_channels::social_feed`]): no title, and for one account's feed
/// its handle, its avatar (the feed's image) and its name (the feed's title)
/// when items don't name an author.
pub fn mark_feed_entries(feed_url: &str, parsed: &ParsedFeed, entries: &mut [NewEntry]) {
    let Some(social) = social_feed(feed_url) else {
        return;
    };
    let account = social.handle.is_some();
    let name = parsed
        .title
        .as_deref()
        .map(|t| account_name(t, social.handle.as_deref()))
        .filter(|n| !n.is_empty());
    for e in entries {
        e.social = true;
        e.title.clear();
        if account {
            e.author_handle.clone_from(&social.handle);
            if e.author_avatar.is_none() {
                e.author_avatar.clone_from(&parsed.icon_url);
            }
            if e.author.is_none() {
                e.author.clone_from(&name);
            }
        }
    }
}

/// The account's display name from a feed title: Mastodon's is the name,
/// Bluesky's `@handle - Name`, Nitter's `Name / @handle`.
fn account_name(title: &str, handle: Option<&str>) -> String {
    let mut name = title.trim();
    if let Some(handle) = handle {
        if let Some(rest) = name.strip_prefix(handle) {
            name = rest.trim_start_matches([' ', '-', '–', '—']).trim();
        }
        if let Some(rest) = name.strip_suffix(handle) {
            name = rest.trim_end_matches([' ', '/', '|']).trim();
        }
    }
    name.to_owned()
}

/// The title to give clients that need one: the entry's own, else the start
/// of its text (about [`EXCERPT_CHARS`] characters, cut on a word and
/// ellipsised), else its address.
pub fn title_for_clients(title: &str, content_html: &str, url: &str) -> String {
    if !title.trim().is_empty() {
        return title.to_owned();
    }
    excerpt(content_html, EXCERPT_CHARS).unwrap_or_else(|| url.to_owned())
}

/// The start of an HTML fragment's text, at most `max` characters.
pub fn excerpt(content_html: &str, max: usize) -> Option<String> {
    // Paragraph and line breaks become spaces, not run-together words.
    let spaced = content_html
        .replace("</p>", "</p> ")
        .replace("<br>", " ")
        .replace("<br/>", " ")
        .replace("<br />", " ");
    let text = plain_text(&spaced);
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
        return None;
    }
    if text.chars().count() <= max {
        return Some(text);
    }
    let cut: String = text.chars().take(max).collect();
    let cut = match cut.rfind(' ') {
        Some(i) if i > max / 2 => &cut[..i],
        _ => &cut,
    };
    Some(format!(
        "{}…",
        cut.trim_end_matches([' ', ',', ';', ':', '.'])
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(title: &str, icon: Option<&str>) -> ParsedFeed {
        ParsedFeed {
            title: Some(title.into()),
            site_url: None,
            icon_url: icon.map(Into::into),
            entries: Vec::new(),
        }
    }

    fn entry(title: &str) -> NewEntry {
        NewEntry {
            guid: "g".into(),
            url: "https://x.example/1".into(),
            title: title.into(),
            content: "<p>Hello</p>".into(),
            ..NewEntry::default()
        }
    }

    #[test]
    fn mastodon_feed_entries_get_their_author() {
        let mut entries = vec![entry("")];
        mark_feed_entries(
            "https://mastodon.social/@Gargron.rss",
            &feed("Eugen Rochko", Some("https://files.example/a.png")),
            &mut entries,
        );
        let e = &entries[0];
        assert!(e.social);
        assert_eq!(e.author.as_deref(), Some("Eugen Rochko"));
        assert_eq!(e.author_handle.as_deref(), Some("@Gargron@mastodon.social"));
        assert_eq!(
            e.author_avatar.as_deref(),
            Some("https://files.example/a.png")
        );
    }

    #[test]
    fn bluesky_and_nitter_names_and_titles() {
        let mut entries = vec![entry("")];
        mark_feed_entries(
            "https://bsky.app/profile/pfrazee.com/rss",
            &feed("@pfrazee.com - P(aul) Frazee", None),
            &mut entries,
        );
        assert_eq!(entries[0].author.as_deref(), Some("P(aul) Frazee"));
        assert_eq!(entries[0].author_avatar, None);

        let mut entries = vec![entry("The whole tweet text as a title")];
        mark_feed_entries(
            "https://nitter.net/rustlang/rss",
            &feed("Rust Language / @rustlang", None),
            &mut entries,
        );
        assert_eq!(entries[0].title, "");
        assert_eq!(entries[0].author.as_deref(), Some("Rust Language"));
        assert_eq!(entries[0].author_handle.as_deref(), Some("@rustlang"));
    }

    #[test]
    fn other_feeds_are_left_alone() {
        let mut entries = vec![entry("A title")];
        mark_feed_entries(
            "https://blog.example.com/feed",
            &feed("Blog", None),
            &mut entries,
        );
        assert!(!entries[0].social);
        assert_eq!(entries[0].title, "A title");
    }

    #[test]
    fn titles_for_clients() {
        assert_eq!(title_for_clients("Own", "<p>x</p>", "u"), "Own");
        assert_eq!(
            title_for_clients("", "<p>Hello &amp; welcome</p><p>Second</p>", "u"),
            "Hello & welcome Second"
        );
        let long = format!("<p>{}</p>", "word ".repeat(40));
        let t = title_for_clients("", &long, "u");
        assert!(
            t.ends_with('…') && t.chars().count() <= EXCERPT_CHARS + 1,
            "{t}"
        );
        assert_eq!(title_for_clients(" ", "", "https://x/1"), "https://x/1");
    }
}
