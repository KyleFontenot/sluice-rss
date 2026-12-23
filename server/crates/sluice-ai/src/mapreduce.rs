//! Digests that don't leave details out, in two steps.
//!
//! *Map*: every post gets its own summary that keeps the concrete facts
//! (several short posts to a call). *Reduce*: the model groups the posts
//! into topics and writes an overview; Sluice builds every section from
//! the posts' own summaries, and every link from the posts' addresses, so
//! a confused model can neither drop a post nor break a link. A post the
//! model's answer leaves out goes into "Other posts".

use std::collections::{HashMap, HashSet};

use serde_json::Value;
use sluice_sources::parse::plain_text;
use sluice_store::{DigestPost, DigestSection};

use crate::json;

/// Characters of one post's text sent to the map step.
pub const MAP_POST_CHARS: usize = 8_000;
/// Characters of post text in one map call.
pub const MAP_CALL_CHARS: usize = 14_000;
/// Posts in one map call.
pub const MAP_CALL_POSTS: usize = 6;
/// A post this short (in words) is its own summary: no call.
pub const SHORT_POST_WORDS: usize = 70;
/// Posts in one reduce call.
pub const REDUCE_CALL_POSTS: usize = 30;
/// Characters of summaries in one reduce call.
pub const REDUCE_CALL_CHARS: usize = 14_000;
/// Posts a briefing or catch-up puts first, as "Top stories".
pub const TOP_STORIES: usize = 5;

pub const MAP_SYSTEM: &str = "You summarise posts for a digest whose reader must not miss any detail. For each numbered post write 2 to 4 plain sentences that keep the concrete facts: names of people, companies, projects and products; numbers, prices, dates, versions and places; and a short quote when the wording matters. Say what happened, what was released or decided, or what the post argues. Use only what the post says: no speculation, no outside knowledge. If something is unclear, write \"unclear\" rather than guess. No preamble, no markdown. Reply with only JSON: {\"summaries\": [{\"n\": 1, \"summary\": \"...\"}]}, one entry for every post.";

pub const REDUCE_SYSTEM: &str = "You organise a digest of posts. Group the posts into topics: posts about the same subject go together, and each post goes in exactly one topic. Give each topic a short name (2 to 5 words). Then write an overview of 2 to 4 sentences on the most important news across all posts, keeping concrete names and numbers. Use only facts from the summaries. Reply with only JSON: {\"overview\": \"...\", \"topics\": [{\"title\": \"...\", \"posts\": [1, 4]}]}. Every post number must appear in one topic. Plain text, no markdown.";

pub const OVERVIEW_SYSTEM: &str = "You write the opening of a digest: 2 to 4 plain sentences on the most important news across these topics, keeping concrete names and numbers. Use only what is given. No preamble, no markdown.";

/// A post going into a digest.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub entry_id: i64,
    pub channel_id: i64,
    pub channel_title: String,
    pub title: String,
    pub url: String,
    /// Plain text of the post (full text when Sluice has it).
    pub text: String,
    /// Its summary: the entry's own, or written by the map step.
    pub summary: Option<String>,
    /// Briefings: 1 for the best-ranked post.
    pub rank: Option<i64>,
}

impl Item {
    pub fn new(
        entry: &sluice_store::Entry,
        channel_title: &str,
        summary: Option<String>,
        rank: Option<i64>,
    ) -> Self {
        Self {
            entry_id: entry.id,
            channel_id: entry.channel_id,
            channel_title: channel_title.to_owned(),
            title: sluice_sources::social::title_for_clients(
                &entry.title,
                &entry.content,
                &entry.url,
            ),
            url: entry.url.clone(),
            text: plain_text(&entry.content),
            summary: summary.filter(|s| !s.trim().is_empty()),
            rank,
        }
    }

    /// Short enough to stand as its own summary.
    pub fn is_short(&self) -> bool {
        self.text.split_whitespace().count() <= SHORT_POST_WORDS
    }

    /// What stands in for a summary when none could be written: the start
    /// of the post's own text.
    pub fn excerpt(&self) -> String {
        let text = self.text.trim();
        if text.chars().count() <= 400 {
            return text.to_owned();
        }
        let cut: String = text.chars().take(400).collect();
        let cut = cut
            .rsplit_once(' ')
            .map_or(cut.as_str(), |(head, _)| head)
            .to_owned();
        format!("{cut}…")
    }

    fn post(&self, summary: Option<String>) -> DigestPost {
        DigestPost {
            entry_id: self.entry_id,
            channel_id: self.channel_id,
            channel_title: self.channel_title.clone(),
            title: self.title.trim().to_owned(),
            url: self.url.clone(),
            summary,
            rank: self.rank,
        }
    }
}

/// Splits the posts needing a map call into batches within the per-call
/// budget. Indexes into `items`.
pub fn map_batches(items: &[Item], needs: &[usize]) -> Vec<Vec<usize>> {
    let mut out: Vec<Vec<usize>> = Vec::new();
    let mut chars = 0;
    for &i in needs {
        let len = items[i].text.chars().count().min(MAP_POST_CHARS);
        let full = out
            .last()
            .is_none_or(|b| b.len() >= MAP_CALL_POSTS || chars + len > MAP_CALL_CHARS);
        if full {
            out.push(Vec::new());
            chars = 0;
        }
        if let Some(b) = out.last_mut() {
            b.push(i);
        }
        chars += len;
    }
    out
}

pub fn map_prompt(items: &[Item], batch: &[usize]) -> String {
    let mut out = String::from("Posts:\n");
    for (n, &i) in batch.iter().enumerate() {
        let item = &items[i];
        let body: String = item.text.chars().take(MAP_POST_CHARS).collect();
        out.push_str(&format!(
            "\n{}. Title: {}\nSource: {}\n{}\n",
            n + 1,
            item.title.trim(),
            item.channel_title,
            body.trim()
        ));
    }
    out
}

/// The map step's summaries by post number (1-based), as many as could be read.
pub fn parse_map(reply: &str, count: usize) -> Vec<Option<String>> {
    let mut out = vec![None; count];
    let parsed = json::extract(reply);
    let list = parsed.as_ref().and_then(|v| match v {
        Value::Array(a) => Some(a.clone()),
        Value::Object(_) => v.get("summaries").and_then(Value::as_array).cloned(),
        _ => None,
    });
    match list {
        Some(list) => {
            for (pos, entry) in list.iter().enumerate() {
                let n = json::num_field(entry, "n")
                    .and_then(|n| usize::try_from(n as i64).ok())
                    .filter(|n| (1..=count).contains(n))
                    .unwrap_or(pos + 1);
                if n > count {
                    continue;
                }
                if let Some(s) = json::str_field(entry, "summary").map(|s| clean_text(&s)) {
                    out[n - 1] = Some(s).filter(|s| !s.is_empty());
                }
            }
        }
        // One post and a plain-text answer: that's its summary.
        None if count == 1 && parsed.is_none() => {
            let text = clean_text(reply);
            if !text.is_empty() {
                out[0] = Some(text);
            }
        }
        None => {}
    }
    out
}

/// Strips labels and markdown a model may add anyway.
pub fn clean_text(text: &str) -> String {
    let s = crate::summary::clean(text);
    s.replace("**", "").trim().to_owned()
}

/// Splits `subset` of the posts into reduce chunks within the per-call budget.
pub fn reduce_chunks(items: &[Item], subset: &[usize]) -> Vec<Vec<usize>> {
    let mut out: Vec<Vec<usize>> = Vec::new();
    let mut chars = 0;
    for &i in subset {
        let item = &items[i];
        let len = item.title.len() + item.summary.as_deref().map_or(0, str::len) + 40;
        let full = out
            .last()
            .is_none_or(|c| c.len() >= REDUCE_CALL_POSTS || chars + len > REDUCE_CALL_CHARS);
        if full {
            out.push(Vec::new());
            chars = 0;
        }
        if let Some(c) = out.last_mut() {
            c.push(i);
        }
        chars += len;
    }
    out
}

pub fn reduce_prompt(name: &str, items: &[Item], chunk: &[usize]) -> String {
    let mut out = format!("Digest: {name}\nPosts:\n");
    for (n, &i) in chunk.iter().enumerate() {
        let item = &items[i];
        out.push_str(&format!(
            "\n{}. {} ({})\n{}\n",
            n + 1,
            item.title.trim(),
            item.channel_title,
            item.summary.as_deref().unwrap_or("").trim()
        ));
    }
    out
}

/// A topic as the model proposed it: a name and indexes into the items.
#[derive(Debug, Clone, PartialEq)]
pub struct Topic {
    pub title: String,
    pub members: Vec<usize>,
}

/// Reads a reduce reply for `chunk` (post numbers are 1-based within the
/// chunk). Returns the overview and the topics, with indexes into the
/// items; anything unusable is left out (the merge puts those posts in
/// "Other posts").
pub fn parse_reduce(reply: &str, chunk: &[usize]) -> (Option<String>, Vec<Topic>) {
    let Some(v) = json::extract(reply) else {
        return (None, Vec::new());
    };
    let overview = json::str_field(&v, "overview").map(|s| clean_text(&s));
    let topics = v
        .get("topics")
        .or_else(|| v.get("themes"))
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|t| {
                    let title = json::str_field(t, "title").map(|s| clean_text(&s))?;
                    let members = t
                        .get("posts")
                        .or_else(|| t.get("items"))
                        .and_then(Value::as_array)
                        .map(|ns| {
                            ns.iter()
                                .filter_map(|n| match n {
                                    Value::Number(n) => n.as_f64(),
                                    Value::String(s) => s.trim().parse().ok(),
                                    _ => None,
                                })
                                .filter_map(|n| usize::try_from(n as i64 - 1).ok())
                                .filter_map(|n| chunk.get(n).copied())
                                .collect()
                        })
                        .unwrap_or_default();
                    Some(Topic { title, members })
                })
                .collect()
        })
        .unwrap_or_default();
    (overview, topics)
}

/// Merges topics with the same name (ignoring case), keeping the first
/// one's place.
pub fn merge_topics(topics: Vec<Topic>) -> Vec<Topic> {
    let mut out: Vec<Topic> = Vec::new();
    let mut by_name: HashMap<String, usize> = HashMap::new();
    for t in topics {
        let key = t.title.to_lowercase();
        match by_name.get(&key) {
            Some(&i) => out[i].members.extend(t.members),
            None => {
                by_name.insert(key, out.len());
                out.push(t);
            }
        }
    }
    out
}

pub const OTHER_POSTS: &str = "Other posts";
pub const TOP_STORIES_TITLE: &str = "Top stories";
pub const LISTED_TITLE: &str = "Also in this period";

/// The digest's sections: `pinned` posts first ("Top stories"), then the
/// model's topics, then "Other posts" for every summarised post the topics
/// left out, then `listed` (posts only listed, without a summary). Every
/// item appears exactly once: a post is never dropped, never repeated.
pub fn assemble(
    items: &[Item],
    pinned: &[usize],
    topics: &[Topic],
    listed: &[usize],
) -> Vec<DigestSection> {
    let mut used: HashSet<usize> = HashSet::new();
    let mut sections = Vec::new();
    let summary_of = |i: usize| -> Option<String> {
        Some(
            items[i]
                .summary
                .clone()
                .unwrap_or_else(|| items[i].excerpt()),
        )
        .filter(|s| !s.is_empty())
    };
    let pinned: Vec<usize> = pinned
        .iter()
        .copied()
        .filter(|i| *i < items.len() && used.insert(*i))
        .collect();
    if !pinned.is_empty() {
        sections.push(DigestSection {
            title: TOP_STORIES_TITLE.into(),
            summary: None,
            items: pinned
                .iter()
                .map(|&i| items[i].post(summary_of(i)))
                .collect(),
        });
    }
    // Listed posts are reserved for the last section.
    let listed: Vec<usize> = listed
        .iter()
        .copied()
        .filter(|i| *i < items.len() && !used.contains(i))
        .collect();
    let reserved: HashSet<usize> = listed.iter().copied().collect();
    for t in topics {
        let members: Vec<usize> = t
            .members
            .iter()
            .copied()
            .filter(|i| *i < items.len() && !reserved.contains(i) && used.insert(*i))
            .collect();
        if members.is_empty() || t.title.trim().is_empty() {
            for i in members {
                used.remove(&i);
            }
            continue;
        }
        sections.push(DigestSection {
            title: t.title.trim().to_owned(),
            summary: None,
            items: members
                .iter()
                .map(|&i| items[i].post(summary_of(i)))
                .collect(),
        });
    }
    let rest: Vec<usize> = (0..items.len())
        .filter(|i| !used.contains(i) && !reserved.contains(i))
        .collect();
    if !rest.is_empty() {
        for &i in &rest {
            used.insert(i);
        }
        sections.push(DigestSection {
            title: if sections.is_empty() {
                "Posts".into()
            } else {
                OTHER_POSTS.into()
            },
            summary: None,
            items: rest.iter().map(|&i| items[i].post(summary_of(i))).collect(),
        });
    }
    if !listed.is_empty() {
        sections.push(DigestSection {
            title: LISTED_TITLE.into(),
            summary: None,
            items: listed.iter().map(|&i| items[i].post(None)).collect(),
        });
    }
    sections
}

pub fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Only web addresses become links.
fn link(url: &str, inner: &str) -> String {
    let u = url.trim();
    if u.starts_with("https://") || u.starts_with("http://") {
        format!("<a href=\"{}\">{inner}</a>", escape(u))
    } else {
        inner.to_owned()
    }
}

/// The digest as HTML: overview, a heading per section with each post's
/// summary and link, and the list of covered posts. Sanitised by the caller.
pub fn render_html(overview: &str, sections: &[DigestSection]) -> String {
    let mut html = String::new();
    if !overview.trim().is_empty() {
        html.push_str(&format!("<p>{}</p>\n", escape(overview.trim())));
    }
    let mut covered: Vec<&DigestPost> = Vec::new();
    for s in sections {
        html.push_str(&format!("<h3>{}</h3>\n<ul>\n", escape(&s.title)));
        for p in &s.items {
            covered.push(p);
            let title = format!("<strong>{}</strong>", escape(p.title.trim()));
            html.push_str(&format!(
                "<li><p>{} <small>· {}</small></p>",
                link(&p.url, &title),
                escape(&p.channel_title)
            ));
            if let Some(summary) = p.summary.as_deref().filter(|s| !s.trim().is_empty()) {
                html.push_str(&format!("<p>{}</p>", escape(summary.trim())));
            }
            html.push_str("</li>\n");
        }
        html.push_str("</ul>\n");
    }
    if !covered.is_empty() {
        html.push_str("<h3>Covered posts</h3>\n<ol>\n");
        for p in covered {
            html.push_str(&format!(
                "<li>{} <small>· {}</small></li>\n",
                link(&p.url, &escape(p.title.trim())),
                escape(&p.channel_title)
            ));
        }
        html.push_str("</ol>\n");
    }
    html
}

/// "morning", "afternoon", "evening" or "night" for a local hour.
pub fn part_of_day(hour: u32) -> &'static str {
    match hour {
        5..=11 => "morning",
        12..=16 => "afternoon",
        17..=21 => "evening",
        _ => "night",
    }
}

/// "Hacker News — Tuesday digest (23 posts)", "… — Tuesday evening digest
/// (10 posts, part 2 of 3)".
pub fn digest_title(
    channel: &str,
    local: chrono::NaiveDateTime,
    daily: bool,
    posts: usize,
    part: Option<(usize, usize)>,
) -> String {
    use chrono::Timelike;
    let weekday = local.format("%A").to_string();
    let when = if daily {
        weekday
    } else {
        format!("{weekday} {}", part_of_day(local.hour()))
    };
    let count = if posts == 1 {
        "1 post".to_owned()
    } else {
        format!("{posts} posts")
    };
    let part = part
        .filter(|(_, of)| *of > 1)
        .map(|(n, of)| format!(", part {n} of {of}"))
        .unwrap_or_default();
    format!("{} — {when} digest ({count}{part})", channel.trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(n: usize) -> Vec<Item> {
        (1..=n)
            .map(|i| Item {
                entry_id: i as i64 * 10,
                channel_id: 1,
                channel_title: "Feed".into(),
                title: format!("Post {i} <b>"),
                url: format!("https://e.example/{i}"),
                text: format!("Post {i} says version 2.{i} ships on March {i} for $4{i}."),
                summary: Some(format!("Summary {i}: version 2.{i}, March {i}, $4{i}.")),
                rank: None,
            })
            .collect()
    }

    fn ids(sections: &[DigestSection]) -> Vec<i64> {
        let mut all: Vec<i64> = sections
            .iter()
            .flat_map(|s| s.items.iter().map(|p| p.entry_id))
            .collect();
        all.sort_unstable();
        all
    }

    #[test]
    fn never_drops_or_repeats_a_post() {
        let items = items(6);
        let chunk: Vec<usize> = (0..6).collect();
        // Post 2 twice, post 9 doesn't exist, posts 4 and 6 are left out.
        let reply = r#"Here you go: {"overview": "Busy **day**.", "topics": [
            {"title": "Releases", "posts": [1, 2, 9]},
            {"title": "Pricing", "posts": ["2", 3]},
            {"title": "", "posts": [5]}]}"#;
        let (overview, topics) = parse_reduce(reply, &chunk);
        assert_eq!(overview.as_deref(), Some("Busy day."));
        let sections = assemble(&items, &[], &merge_topics(topics), &[]);
        assert_eq!(ids(&sections), vec![10, 20, 30, 40, 50, 60]);
        let titles: Vec<&str> = sections.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, ["Releases", "Pricing", OTHER_POSTS]);
        // The left-out posts keep their own summaries.
        let other = &sections[2];
        assert_eq!(
            other.items.iter().map(|p| p.entry_id).collect::<Vec<_>>(),
            vec![40, 50, 60]
        );
        assert!(other.items[0].summary.as_deref().unwrap().contains("2.4"));
    }

    #[test]
    fn unusable_reply_still_lists_everything() {
        let items = items(3);
        let (overview, topics) = parse_reduce("I can't do that.", &[0, 1, 2]);
        assert!(overview.is_none());
        let sections = assemble(&items, &[], &topics, &[]);
        assert_eq!(sections.len(), 1);
        assert_eq!(sections[0].title, "Posts");
        assert_eq!(ids(&sections), vec![10, 20, 30]);
    }

    #[test]
    fn pinned_and_listed_posts() {
        let items = items(5);
        let topics = vec![Topic {
            title: "All".into(),
            members: vec![0, 1, 2, 3, 4],
        }];
        let sections = assemble(&items, &[1], &topics, &[4]);
        let titles: Vec<&str> = sections.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, [TOP_STORIES_TITLE, "All", LISTED_TITLE]);
        assert_eq!(sections[0].items[0].entry_id, 20);
        assert_eq!(sections[1].items.len(), 3);
        assert_eq!(sections[2].items[0].summary, None);
        assert_eq!(ids(&sections), vec![10, 20, 30, 40, 50]);
    }

    #[test]
    fn chunked_topics_merge_by_name() {
        let merged = merge_topics(vec![
            Topic {
                title: "Rust".into(),
                members: vec![0],
            },
            Topic {
                title: "Go".into(),
                members: vec![1],
            },
            Topic {
                title: "rust".into(),
                members: vec![2],
            },
        ]);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].members, vec![0, 2]);
    }

    #[test]
    fn map_replies_in_many_shapes() {
        let got = parse_map(
            r#"```json
{"summaries": [{"n": 2, "summary": "Second."}, {"n": "1", "summary": "Summary: First."}]}
```"#,
            3,
        );
        assert_eq!(
            got,
            vec![Some("First.".into()), Some("Second.".into()), None]
        );
        assert_eq!(
            parse_map(r#"[{"summary": "A"}, {"summary": "B"}]"#, 2),
            vec![Some("A".into()), Some("B".into())]
        );
        assert_eq!(
            parse_map("Just prose.", 1),
            vec![Some("Just prose.".into())]
        );
        assert_eq!(parse_map("Just prose.", 2), vec![None, None]);
    }

    #[test]
    fn batches_respect_the_budget() {
        let mut items = items(10);
        items[3].text = "x ".repeat(9_000);
        let needs: Vec<usize> = (0..10).collect();
        let batches = map_batches(&items, &needs);
        assert!(batches.iter().all(|b| b.len() <= MAP_CALL_POSTS));
        let flat: Vec<usize> = batches.concat();
        assert_eq!(flat, needs);
        let prompt = map_prompt(&items, &batches[0]);
        assert!(prompt.contains("1. Title: Post 1"));
        // Reduce chunks cover every post once.
        let many = self::items(70);
        let all: Vec<usize> = (0..70).collect();
        let chunks = reduce_chunks(&many, &all);
        assert!(chunks.len() >= 3);
        assert_eq!(chunks.concat(), (0..70).collect::<Vec<_>>());
    }

    #[test]
    fn html_links_come_from_sluice() {
        let mut items = items(2);
        items[1].url = "javascript:alert(1)".into();
        let sections = assemble(&items, &[], &[], &[]);
        let html = render_html("Overview & more", &sections);
        assert!(html.starts_with("<p>Overview &amp; more</p>"));
        assert!(
            html.contains("<a href=\"https://e.example/1\"><strong>Post 1 &lt;b&gt;</strong></a>")
        );
        assert!(!html.contains("javascript:"));
        assert!(html.contains("<h3>Covered posts</h3>"));
        assert_eq!(html.matches("<li>").count(), 4);
    }

    #[test]
    fn titles() {
        let t = chrono::NaiveDate::from_ymd_opt(2026, 12, 22)
            .unwrap()
            .and_hms_opt(19, 0, 0)
            .unwrap();
        assert_eq!(
            digest_title("Hacker News", t, true, 23, None),
            "Hacker News — Tuesday digest (23 posts)"
        );
        assert_eq!(
            digest_title("HN", t, false, 10, Some((2, 3))),
            "HN — Tuesday evening digest (10 posts, part 2 of 3)"
        );
    }

    #[test]
    fn excerpts_cut_on_a_word() {
        let mut item = items(1).remove(0);
        item.text = "word ".repeat(200);
        let e = item.excerpt();
        assert!(e.ends_with('…'));
        assert!(e.chars().count() <= 401);
    }
}
