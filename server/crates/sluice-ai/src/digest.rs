//! Digest prompts and rendering. The model writes prose; Sluice builds the
//! structure and every link itself, so a confused model can't break them.

use serde_json::Value;
use sluice_sources::parse::plain_text;

use crate::hn::Story;
use crate::json;

/// One entry going into a feed digest.
#[derive(Debug, Clone)]
pub struct DigestItem {
    pub title: String,
    pub feed: String,
    pub url: String,
    pub content: String,
    /// The entry's own summary, when it has one.
    pub summary: Option<String>,
}

pub const FEED_SYSTEM: &str = "You write a short digest of recent posts from someone's feeds. Group related posts into a few themes and say what happened. Reply with only JSON:
{\"overview\": \"2 to 4 sentences on the most important things\", \"themes\": [{\"title\": \"short theme name\", \"items\": [1, 4], \"summary\": \"1 or 2 sentences\"}]}
items are the numbers of the posts in that theme. Use at most 6 themes. Plain text only, no markdown.";

pub fn feed_prompt(name: &str, items: &[DigestItem]) -> String {
    let mut out = format!("Digest: {name}\nPosts:\n");
    for (i, item) in items.iter().enumerate() {
        let gist = item.summary.clone().unwrap_or_else(|| {
            let text = plain_text(&item.content);
            text.chars().take(300).collect()
        });
        out.push_str(&format!(
            "\n{}. {} ({})\n{}\n",
            i + 1,
            item.title.trim(),
            item.feed,
            gist.trim()
        ));
    }
    out
}

pub fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn item_li(item: &DigestItem) -> String {
    format!(
        "<li><a href=\"{}\">{}</a> <small>{}</small></li>",
        escape(&item.url),
        escape(item.title.trim()),
        escape(&item.feed)
    )
}

/// Renders a feed digest from the model's reply. Falls back to the reply
/// as plain text plus the full list of posts when it isn't usable JSON.
pub fn render_feed(reply: &str, items: &[DigestItem]) -> String {
    let mut html = String::new();
    let parsed = json::extract(reply);
    let overview = parsed.as_ref().and_then(|v| json::str_field(v, "overview"));
    let themes: Vec<Value> = parsed
        .as_ref()
        .and_then(|v| v.get("themes"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    match &overview {
        Some(text) => html.push_str(&format!("<p>{}</p>\n", escape(text))),
        None => {
            let text = reply.trim();
            if !text.is_empty() && parsed.is_none() {
                for para in text.split("\n\n") {
                    html.push_str(&format!("<p>{}</p>\n", escape(para.trim())));
                }
            }
        }
    }

    let mut used = vec![false; items.len()];
    for theme in &themes {
        let Some(title) = json::str_field(theme, "title") else {
            continue;
        };
        let members: Vec<usize> = theme
            .get("items")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(Value::as_f64)
                    .filter_map(|n| usize::try_from(n as i64 - 1).ok())
                    .filter(|i| *i < items.len() && !used[*i])
                    .collect()
            })
            .unwrap_or_default();
        if members.is_empty() {
            continue;
        }
        html.push_str(&format!("<h3>{}</h3>\n", escape(&title)));
        if let Some(summary) = json::str_field(theme, "summary") {
            html.push_str(&format!("<p>{}</p>\n", escape(&summary)));
        }
        html.push_str("<ul>\n");
        for i in members {
            used[i] = true;
            html.push_str(&item_li(&items[i]));
            html.push('\n');
        }
        html.push_str("</ul>\n");
    }

    let rest: Vec<&DigestItem> = items
        .iter()
        .zip(&used)
        .filter(|(_, u)| !**u)
        .map(|(i, _)| i)
        .collect();
    if !rest.is_empty() {
        let heading = if used.iter().any(|u| *u) {
            "Also"
        } else {
            "Posts"
        };
        html.push_str(&format!("<h3>{heading}</h3>\n<ul>\n"));
        for item in rest {
            html.push_str(&item_li(item));
            html.push('\n');
        }
        html.push_str("</ul>\n");
    }
    html
}

pub const STORY_SYSTEM: &str = "You summarise one Hacker News story for a daily digest. Reply with only JSON:
{\"article\": \"two sentences on what the linked article or post says\", \"discussion\": \"two sentences on what commenters argue about, agree on or add\"}
Plain text only, no markdown.";

pub fn story_prompt(story: &Story, article: Option<&str>, discussion: &str) -> String {
    let body = article
        .or(story.text.as_deref())
        .unwrap_or("(the article could not be read; go by the title and the discussion)");
    format!(
        "Title: {}\nPoints: {}, comments: {}\n\nArticle:\n{}\n\nTop comments:\n{}",
        story.title,
        story.points,
        story.num_comments,
        body.trim(),
        if discussion.trim().is_empty() {
            "(none yet)"
        } else {
            discussion.trim()
        }
    )
}

/// A story's summaries, read leniently: missing parts come back empty.
pub fn parse_story(reply: &str) -> (String, String) {
    match json::extract(reply) {
        Some(v) => (
            json::str_field(&v, "article").unwrap_or_default(),
            json::str_field(&v, "discussion").unwrap_or_default(),
        ),
        None => (reply.trim().to_owned(), String::new()),
    }
}

pub const OVERVIEW_SYSTEM: &str = "You write the opening paragraph of a Hacker News digest: three or four plain sentences on what happened across these stories, most important first. No preamble, no markdown.";

pub fn overview_prompt(stories: &[(Story, String, String)]) -> String {
    let mut out = String::from("Stories:\n");
    for (s, article, _) in stories {
        out.push_str(&format!(
            "- {} ({} points): {}\n",
            s.title, s.points, article
        ));
    }
    out
}

pub fn render_hn(overview: &str, stories: &[(Story, String, String)]) -> String {
    let mut html = String::new();
    if !overview.trim().is_empty() {
        html.push_str(&format!("<p>{}</p>\n", escape(overview.trim())));
    }
    for (s, article, discussion) in stories {
        let link = s.url.clone().unwrap_or_else(|| s.hn_url());
        html.push_str(&format!(
            "<h3><a href=\"{}\">{}</a></h3>\n<p><small>{} points · <a href=\"{}\">{} comments</a></small></p>\n",
            escape(&link),
            escape(&s.title),
            s.points,
            escape(&s.hn_url()),
            s.num_comments
        ));
        if !article.is_empty() {
            html.push_str(&format!("<p>{}</p>\n", escape(article)));
        }
        if !discussion.is_empty() {
            html.push_str(&format!(
                "<p><em>Discussion:</em> {}</p>\n",
                escape(discussion)
            ));
        }
    }
    html
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items() -> Vec<DigestItem> {
        (1..=3)
            .map(|i| DigestItem {
                title: format!("Post {i} <b>"),
                feed: "Feed".into(),
                url: format!("https://e.example/{i}"),
                content: "<p>text</p>".into(),
                summary: None,
            })
            .collect()
    }

    #[test]
    fn feed_digest_uses_themes_and_keeps_every_link() {
        let reply = r#"{"overview": "Busy day.", "themes": [{"title": "Boards", "items": [3, 1, 9], "summary": "New boards."}]}"#;
        let html = render_feed(reply, &items());
        assert!(html.starts_with("<p>Busy day.</p>"));
        assert!(html.contains("<h3>Boards</h3>"));
        assert!(html.contains("Post 3 &lt;b&gt;"));
        // Post 2 wasn't in a theme, so it is listed under "Also".
        assert!(html.contains("<h3>Also</h3>"));
        assert!(html.contains("https://e.example/2"));
    }

    #[test]
    fn feed_digest_falls_back_to_plain_text() {
        let html = render_feed("Things happened.\n\nMore things.", &items());
        assert!(html.contains("<p>Things happened.</p>"));
        assert!(html.contains("<h3>Posts</h3>"));
        assert_eq!(html.matches("<li>").count(), 3);
    }

    #[test]
    fn story_replies() {
        let (a, d) = parse_story(r#"{"article": "A.", "discussion": "D."}"#);
        assert_eq!((a.as_str(), d.as_str()), ("A.", "D."));
        let (a, d) = parse_story("Just text");
        assert_eq!((a.as_str(), d.as_str()), ("Just text", ""));
    }
}
