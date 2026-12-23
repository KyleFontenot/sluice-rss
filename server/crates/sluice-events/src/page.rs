//! Page watcher: reads a page's text (all of it, its main content, or what
//! a CSS selector picks), drops what changes on every load (clock times,
//! relative dates, view counters, long random tokens, whitespace), and
//! posts the lines added and removed since the last check.
//!
//! The first check posts a baseline ("Now watching ..."). With
//! `match_text`, a change is only posted when that text appears on (or
//! disappears from) the page.

use std::sync::OnceLock;

use regex::Regex;
use scraper::{ElementRef, Html, Node, Selector};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::html::{esc, link, truncate};
use crate::http::{self, Request, host_of};
use crate::{Context, EventError, EventItem, MatchWhen, PageWatchConfig, Refresh};

/// Most lines kept from a page.
const MAX_LINES: usize = 4000;
/// Longest line kept.
const MAX_LINE: usize = 800;
/// Lines listed in a post's data (and fewer in its HTML).
const MAX_LISTED: usize = 200;
const HTML_LISTED: usize = 40;

/// What a check remembers.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PageState {
    /// Settings that decide what's compared; a change starts over.
    pub fingerprint: String,
    pub lines: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// A page's text, ready to compare.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub title: Option<String>,
    pub lines: Vec<String>,
}

/// FNV-1a, for a fingerprint that stays the same across Rust versions.
fn fnv(text: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

pub fn fingerprint(c: &PageWatchConfig) -> String {
    fnv(&format!(
        "{}|{:?}|{}|{:?}|{}",
        c.url, c.selector, c.main_content, c.ignore, c.match_regex
    ))
}

const SKIP: [&str; 14] = [
    "script", "style", "noscript", "template", "svg", "iframe", "head", "canvas", "select",
    "option", "input", "textarea", "button", "object",
];
/// Left out of a page's main content.
const CHROME: [&str; 5] = ["nav", "footer", "header", "aside", "form"];
const BLOCK: [&str; 37] = [
    "p",
    "div",
    "li",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "tr",
    "br",
    "section",
    "article",
    "table",
    "ul",
    "ol",
    "dl",
    "dt",
    "dd",
    "blockquote",
    "pre",
    "header",
    "footer",
    "main",
    "figure",
    "figcaption",
    "hr",
    "form",
    "fieldset",
    "details",
    "summary",
    "address",
    "nav",
    "aside",
    "tbody",
    "thead",
    "caption",
];

fn hidden(el: &scraper::node::Element) -> bool {
    el.attr("hidden").is_some()
        || el.attr("aria-hidden") == Some("true")
        || el.attr("style").is_some_and(|s| {
            let s = s.to_ascii_lowercase().replace(' ', "");
            s.contains("display:none") || s.contains("visibility:hidden")
        })
}

fn walk(node: ego_tree::NodeRef<'_, Node>, skip_chrome: bool, out: &mut String) {
    walk_in(node, skip_chrome, false, out);
}

/// Text nodes' own line breaks are just spaces (outside `<pre>`): lines
/// come from block elements.
fn walk_in(node: ego_tree::NodeRef<'_, Node>, skip_chrome: bool, pre: bool, out: &mut String) {
    for child in node.children() {
        match child.value() {
            Node::Text(t) => {
                if pre {
                    out.push_str(t);
                } else {
                    out.push_str(&t.replace(['\n', '\r'], " "));
                }
            }
            Node::Element(el) => {
                let name = el.name();
                if SKIP.contains(&name) || hidden(el) || (skip_chrome && CHROME.contains(&name)) {
                    continue;
                }
                let block = BLOCK.contains(&name);
                if block {
                    out.push('\n');
                } else if matches!(name, "td" | "th") {
                    out.push_str(" \u{2502} ");
                }
                walk_in(child, skip_chrome, pre || name == "pre", out);
                if block {
                    out.push('\n');
                }
            }
            _ => {}
        }
    }
}

struct Noise {
    patterns: Vec<Regex>,
    token: Regex,
    space: Regex,
}

fn noise() -> &'static Noise {
    static NOISE: OnceLock<Noise> = OnceLock::new();
    NOISE.get_or_init(|| {
        let r = |p: &str| Regex::new(p).expect("noise pattern");
        Noise {
            patterns: vec![
                // 2026-12-22T18:04:05Z, 2026-12-22 18:04
                r(r"\b\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}(?::\d{2}(?:\.\d+)?)?(?:Z|[+-]\d{2}:?\d{2})?"),
                // 6:04 PM, 18:04:05, 6:04pm PST
                r(r"(?i)\b\d{1,2}:\d{2}(?::\d{2})?\s*(?:[ap]\.?m\.?)?(?:\s*[A-Z]{2,4}T)?\b"),
                // 5 minutes ago, an hour ago, just now
                r(r"(?i)\b(?:\d+|an?|one)\s+(?:seconds?|secs?|minutes?|mins?|hours?|hrs?|days?|weeks?|months?|years?)\s+ago\b"),
                r(r"(?i)\bjust now\b"),
                // 1,234 views, 12 comments, 3 people are viewing this
                r(r"(?i)\b\d[\d,.]*[km]?\s*(?:views?|comments?|likes?|shares?|reactions?|replies|watching|online|visitors?|(?:people|others) (?:are )?(?:viewing|looking)(?: at)?(?: this)?)\b"),
                // © 2025-2026
                r(r"(?:©|\(c\)|copyright)\s*\d{4}(?:\s*[-–]\s*\d{4})?"),
            ],
            token: r(r"[A-Za-z0-9_\-+/=]{20,}"),
            space: r(r"\s+"),
        }
    })
}

/// The user's ignore list as patterns.
fn ignore_patterns(c: &PageWatchConfig) -> Vec<Regex> {
    c.ignore
        .iter()
        .filter_map(|p| {
            let p = if c.match_regex {
                p.clone()
            } else {
                format!("(?i){}", regex::escape(p))
            };
            regex::RegexBuilder::new(&p)
                .size_limit(1 << 20)
                .build()
                .ok()
        })
        .collect()
}

/// One line without noise; empty when nothing is left.
fn clean_line(line: &str, extra: &[Regex]) -> String {
    let n = noise();
    let mut s = n.space.replace_all(line, " ").into_owned();
    for p in n.patterns.iter().chain(extra) {
        s = p.replace_all(&s, " ").into_owned();
    }
    // Nonces, hashes, session ids: long runs with both letters and digits.
    s = n
        .token
        .replace_all(&s, |caps: &regex::Captures<'_>| {
            let t = &caps[0];
            let digits = t.chars().any(|c| c.is_ascii_digit());
            let letters = t.chars().any(|c| c.is_ascii_alphabetic());
            if digits && letters {
                String::new()
            } else {
                t.to_owned()
            }
        })
        .into_owned();
    let s = n.space.replace_all(&s, " ");
    let s = s.trim();
    // Only punctuation and separators left.
    if !s.chars().any(char::is_alphanumeric) {
        return String::new();
    }
    truncate(s, MAX_LINE)
}

/// Reads the text to compare from a page.
pub fn extract(html: &str, c: &PageWatchConfig) -> Result<Snapshot, EventError> {
    let doc = Html::parse_document(html);
    let title = Selector::parse("title")
        .ok()
        .and_then(|s| doc.select(&s).next())
        .map(|t| {
            t.text()
                .collect::<String>()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        })
        .filter(|t| !t.is_empty());
    let mut raw = String::new();
    if let Some(sel) = &c.selector {
        let selector = Selector::parse(sel)
            .map_err(|_| EventError::invalid("selector is not a valid CSS selector"))?;
        let mut any = false;
        for el in doc.select(&selector) {
            any = true;
            raw.push('\n');
            walk(*el, false, &mut raw);
        }
        if !any {
            return Err(EventError::NotFound(format!(
                "nothing on the page matches the selector {sel}"
            )));
        }
    } else {
        let root = if c.main_content {
            main_content(&doc)
        } else {
            None
        };
        match root {
            Some(el) => walk(*el, true, &mut raw),
            None => walk(*doc.root_element(), c.main_content, &mut raw),
        }
    }
    let extra = ignore_patterns(c);
    let mut lines: Vec<String> = Vec::new();
    for line in raw.lines() {
        let line = clean_line(line, &extra);
        if line.is_empty() || lines.last() == Some(&line) {
            continue;
        }
        lines.push(line);
        if lines.len() >= MAX_LINES {
            break;
        }
    }
    Ok(Snapshot { title, lines })
}

/// The page's main content: `<main>`, `[role=main]`, the largest
/// `<article>`, `#content`... when it holds a fair share of text.
fn main_content(doc: &Html) -> Option<ElementRef<'_>> {
    let len = |el: &ElementRef<'_>| el.text().map(str::len).sum::<usize>();
    for sel in [
        "main",
        "[role=main]",
        "article",
        "#content",
        "#main",
        ".content",
        "#main-content",
    ] {
        let selector = Selector::parse(sel).ok()?;
        let best = doc.select(&selector).max_by_key(len);
        if let Some(el) = best
            && len(&el) >= 200
        {
            return Some(el);
        }
    }
    None
}

/// Lines added and removed from `old` to `new`, in page order.
pub fn diff(old: &[String], new: &[String]) -> (Vec<String>, Vec<String>) {
    let prefix = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let (old, new) = (&old[prefix..], &new[prefix..]);
    let suffix = old
        .iter()
        .rev()
        .zip(new.iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let old = &old[..old.len() - suffix];
    let new = &new[..new.len() - suffix];
    let (n, m) = (old.len(), new.len());
    if n == 0 || m == 0 {
        return (new.to_vec(), old.to_vec());
    }
    if n * m > 4_000_000 {
        // Too big to align: what is in one and not the other.
        let olds: std::collections::HashSet<&String> = old.iter().collect();
        let news: std::collections::HashSet<&String> = new.iter().collect();
        return (
            new.iter().filter(|l| !olds.contains(l)).cloned().collect(),
            old.iter().filter(|l| !news.contains(l)).cloned().collect(),
        );
    }
    // Longest common subsequence, then walk it.
    let mut table = vec![0u32; (n + 1) * (m + 1)];
    let at = |i: usize, j: usize| i * (m + 1) + j;
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            table[at(i, j)] = if old[i] == new[j] {
                table[at(i + 1, j + 1)] + 1
            } else {
                table[at(i + 1, j)].max(table[at(i, j + 1)])
            };
        }
    }
    let (mut added, mut removed) = (Vec::new(), Vec::new());
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if old[i] == new[j] {
            i += 1;
            j += 1;
        } else if table[at(i + 1, j)] >= table[at(i, j + 1)] {
            removed.push(old[i].clone());
            i += 1;
        } else {
            added.push(new[j].clone());
            j += 1;
        }
    }
    removed.extend(old[i..].iter().cloned());
    added.extend(new[j..].iter().cloned());
    (added, removed)
}

/// Whether the page's text holds `match_text`.
pub fn matches(c: &PageWatchConfig, lines: &[String]) -> Option<bool> {
    let wanted = c.match_text.as_deref()?;
    let text = lines.join("\n");
    Some(if c.match_regex {
        regex::RegexBuilder::new(wanted)
            .case_insensitive(true)
            .size_limit(1 << 20)
            .build()
            .is_ok_and(|r| r.is_match(&text))
    } else {
        text.to_lowercase().contains(&wanted.to_lowercase())
    })
}

/// Recognises a bot wall or robot check: Cloudflare's "Just a moment...",
/// captcha pages, "Robot or human?". `None` when the page looks real.
pub fn blocked_by(status: u16, body: &str) -> Option<&'static str> {
    let head: String = body.chars().take(20_000).collect::<String>().to_lowercase();
    let title = head
        .split("<title")
        .nth(1)
        .and_then(|t| t.split_once('>'))
        .map(|(_, t)| t.split("</title").next().unwrap_or("").trim().to_owned())
        .unwrap_or_default();
    if title.contains("just a moment")
        || head.contains("cf-chl-")
        || head.contains("challenge-platform")
    {
        return Some("a Cloudflare bot check");
    }
    if title.contains("robot or human")
        || title.contains("robot check")
        || title.contains("are you a robot")
        || title.contains("access denied")
        || title.contains("attention required")
        || head.contains("/errors/validatecaptcha")
        || head.contains("px-captcha")
        || head.contains("captcha-delivery.com")
        || head.contains("g-recaptcha")
        || head.contains("h-captcha")
        || head.contains("to discuss automated access to amazon data")
    {
        return Some("a robot check");
    }
    if status == 403 || (status == 429 && head.contains("local_rate_limited")) {
        return Some("automated access refusal");
    }
    None
}

/// Fetches a page as HTML, with bot walls reported as [`EventError::Blocked`].
pub(crate) async fn fetch_html(ctx: &Context<'_>, url: &str) -> Result<http::Got, EventError> {
    let got = http::get(
        ctx.http,
        url,
        &Request {
            accept: "text/html,application/xhtml+xml;q=0.9,*/*;q=0.5",
            headers: &[("accept-language", "en-US,en;q=0.8")],
            ..Request::default()
        },
    )
    .await?;
    let host = host_of(url);
    if let Some(why) = blocked_by(got.status, &got.body) {
        return Err(EventError::Blocked(format!(
            "{host} refused the check ({why}); Sluice doesn't get around those and will try again later"
        )));
    }
    match got.status {
        200..=299 => Ok(got),
        404 | 410 => Err(EventError::NotFound(format!(
            "{host} says the page is gone ({})",
            got.status
        ))),
        429 => Err(EventError::RateLimited(host)),
        s => Err(EventError::source(format!("{host} answered HTTP {s}"))),
    }
}

fn list(lines: &[String], class: &str, tag: &str) -> String {
    let mut out = format!("<ul class=\"{class}\">");
    for l in lines.iter().take(HTML_LISTED) {
        out.push_str(&format!("<li><{tag}>{}</{tag}></li>", esc(l)));
    }
    if lines.len() > HTML_LISTED {
        out.push_str(&format!(
            "<li>… and {} more</li>",
            lines.len() - HTML_LISTED
        ));
    }
    out.push_str("</ul>");
    out
}

/// Builds the post for a change.
pub fn change_item(
    c: &PageWatchConfig,
    title: &str,
    added: &[String],
    removed: &[String],
    matched: Option<bool>,
    now: chrono::DateTime<chrono::Utc>,
) -> EventItem {
    let what = match (matched, c.match_text.as_deref()) {
        (Some(true), Some(m)) => format!("“{}” appeared on {title}", truncate(m, 60)),
        (Some(false), Some(m)) => format!("“{}” is gone from {title}", truncate(m, 60)),
        _ => format!("{title} changed"),
    };
    let mut html = format!(
        "<p>{} on {}: {} added, {} removed.</p>",
        if matched.is_some() {
            "A change"
        } else {
            "The page changed"
        },
        link(&c.url, &host_of(&c.url)),
        plural(added.len(), "line"),
        plural(removed.len(), "line"),
    );
    if !added.is_empty() {
        html.push_str("<h4>Added</h4>");
        html.push_str(&list(added, "diff-added", "ins"));
    }
    if !removed.is_empty() {
        html.push_str("<h4>Removed</h4>");
        html.push_str(&list(removed, "diff-removed", "del"));
    }
    EventItem {
        guid: format!("page:change:{}", now.timestamp()),
        item_type: "page_change".to_owned(),
        title: what,
        html,
        url: c.url.clone(),
        data: json!({
            "url": c.url,
            "page_title": title,
            "selector": c.selector,
            "added": added.iter().take(MAX_LISTED).collect::<Vec<_>>(),
            "removed": removed.iter().take(MAX_LISTED).collect::<Vec<_>>(),
            "added_count": added.len(),
            "removed_count": removed.len(),
            "match_text": c.match_text,
            "matched": matched,
            "checked_at": now.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        }),
        published: now,
        notable: false,
    }
}

fn plural(n: usize, noun: &str) -> String {
    if n == 1 {
        format!("1 {noun}")
    } else {
        format!("{n} {noun}s")
    }
}

fn baseline_item(
    c: &PageWatchConfig,
    title: &str,
    snap: &Snapshot,
    matched: Option<bool>,
    fingerprint: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> EventItem {
    let excerpt: Vec<&String> = snap.lines.iter().take(12).collect();
    let mut html = format!(
        "<p>Sluice is watching {} and will post what changes{}.</p>",
        link(&c.url, title),
        match (&c.match_text, c.match_when) {
            (Some(m), MatchWhen::Appears) => format!(" when “{}” appears", esc(m)),
            (Some(m), MatchWhen::Disappears) => format!(" when “{}” disappears", esc(m)),
            (Some(m), MatchWhen::Either) => format!(" when “{}” appears or disappears", esc(m)),
            (None, _) => String::new(),
        }
    );
    html.push_str("<blockquote>");
    for l in &excerpt {
        html.push_str(&format!("<p>{}</p>", esc(l)));
    }
    html.push_str("</blockquote>");
    EventItem {
        guid: format!("page:baseline:{fingerprint}"),
        item_type: "page_change".to_owned(),
        title: format!("Now watching {title}"),
        html,
        url: c.url.clone(),
        data: json!({
            "baseline": true,
            "url": c.url,
            "page_title": title,
            "selector": c.selector,
            "excerpt": excerpt,
            "line_count": snap.lines.len(),
            "match_text": c.match_text,
            "matched": matched,
            "checked_at": now.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        }),
        published: now,
        notable: false,
    }
}

/// What the check decides from the previous state and the new snapshot
/// (no network: tested directly).
pub fn decide(
    c: &PageWatchConfig,
    previous: Option<&PageState>,
    snap: Snapshot,
    now: chrono::DateTime<chrono::Utc>,
) -> (Vec<EventItem>, PageState) {
    let fp = fingerprint(c);
    let title = snap.title.clone().unwrap_or_else(|| host_of(&c.url));
    let matched = matches(c, &snap.lines);
    let mut items = Vec::new();
    match previous.filter(|p| p.fingerprint == fp) {
        None => items.push(baseline_item(c, &title, &snap, matched, &fp, now)),
        Some(prev) => {
            let (added, removed) = diff(&prev.lines, &snap.lines);
            if !added.is_empty() || !removed.is_empty() {
                let post = match (matched, prev.matched) {
                    (Some(now_m), Some(was)) => {
                        now_m != was
                            && match c.match_when {
                                MatchWhen::Appears => now_m,
                                MatchWhen::Disappears => !now_m,
                                MatchWhen::Either => true,
                            }
                    }
                    (Some(now_m), None) => now_m && c.match_when != MatchWhen::Disappears,
                    _ => true,
                };
                if post {
                    items.push(change_item(c, &title, &added, &removed, matched, now));
                }
            }
        }
    }
    // Keep the state a reasonable size.
    let mut lines = snap.lines;
    let mut total = 0;
    lines.retain(|l| {
        total += l.len();
        total < 400_000
    });
    (
        items,
        PageState {
            fingerprint: fp,
            lines,
            matched,
            title: Some(title),
        },
    )
}

pub async fn refresh(c: &PageWatchConfig, ctx: &Context<'_>) -> Result<Refresh, EventError> {
    let got = fetch_html(ctx, &c.url).await?;
    let snap = extract(&got.body, c)?;
    if snap.lines.is_empty() {
        return Err(EventError::source(format!(
            "{} sent a page without text Sluice can read (it may be built by JavaScript); try a selector or another address",
            host_of(&c.url)
        )));
    }
    let previous: Option<PageState> = ctx
        .state
        .and_then(|s| serde_json::from_value(s.clone()).ok());
    let title = snap.title.clone();
    let (items, state) = decide(c, previous.as_ref(), snap, ctx.now);
    Ok(Refresh {
        items,
        state: serde_json::to_value(state).unwrap_or_default(),
        next_check: crate::next_check(ctx.now, c.interval_minutes),
        title,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> PageWatchConfig {
        PageWatchConfig {
            url: "https://example.com/status".into(),
            selector: None,
            main_content: true,
            interval_minutes: 60,
            ignore: vec![],
            match_text: None,
            match_when: MatchWhen::Appears,
            match_regex: false,
        }
    }

    #[test]
    fn noise_is_ignored() {
        let c = config();
        let a = "<html><head><title>T</title><script>var nonce='a8f9c2d1e4b7a6c5d3e2f1a0';</script></head><body><nav>Menu</nav><main><h1>Status</h1><p>All systems normal.</p><p>Updated 6:04 PM PST · 5 minutes ago · 1,234 views</p><p>req id 9f8e7d6c5b4a39281706f5e4d3c2b1a0</p><p>© 2026 Example</p></main></body></html>";
        let b = a
            .replace("6:04 PM", "6:19 PM")
            .replace("5 minutes ago", "20 minutes ago")
            .replace("1,234 views", "1,301 views")
            .replace(
                "9f8e7d6c5b4a39281706f5e4d3c2b1a0",
                "0a1b2c3d4e5f60718293a4b5c6d7e8f9",
            )
            .replace("All systems", "All  systems");
        let sa = extract(a, &c).unwrap();
        let sb = extract(&b, &c).unwrap();
        assert_eq!(sa.lines, sb.lines);
        assert!(sa.lines.contains(&"All systems normal.".to_owned()));
        assert!(!sa.lines.iter().any(|l| l.contains("Menu")));
    }

    #[test]
    fn diffs_lines() {
        let old: Vec<String> = ["a", "b", "c", "d"].map(String::from).to_vec();
        let new: Vec<String> = ["a", "c", "x", "d", "e"].map(String::from).to_vec();
        let (added, removed) = diff(&old, &new);
        assert_eq!(added, ["x", "e"]);
        assert_eq!(removed, ["b"]);
    }

    #[test]
    fn baseline_then_change_then_match() {
        let mut c = config();
        let now = chrono::Utc::now();
        let snap = |t: &str| Snapshot {
            title: Some("Shop".into()),
            lines: t.lines().map(String::from).collect(),
        };
        let (items, state) = decide(&c, None, snap("Widget\nSold out"), now);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].data["baseline"], true);
        let (items, state) = decide(&c, Some(&state), snap("Widget\nSold out"), now);
        assert!(items.is_empty());
        let (items, _) = decide(&c, Some(&state), snap("Widget\nIn stock"), now);
        assert_eq!(items[0].data["added"][0], "In stock");
        assert_eq!(items[0].data["removed"][0], "Sold out");

        // Only when "in stock" appears.
        c.match_text = Some("in stock".into());
        let (_, state) = decide(&c, None, snap("Widget\nSold out"), now);
        let (items, state) = decide(&c, Some(&state), snap("Widget\nSold out\nNew colour"), now);
        assert!(items.is_empty(), "a change without the match isn't posted");
        let (items, _) = decide(&c, Some(&state), snap("Widget\nIn stock"), now);
        assert_eq!(items.len(), 1);
        assert!(items[0].title.contains("appeared"));
    }

    #[test]
    fn selector_and_blocks() {
        let mut c = config();
        c.selector = Some("#price".into());
        let s = extract("<div id=price>$10</div><div>other</div>", &c).unwrap();
        assert_eq!(s.lines, ["$10"]);
        c.selector = Some("#nope".into());
        assert!(matches!(
            extract("<p>x</p>", &c),
            Err(EventError::NotFound(_))
        ));
        assert!(blocked_by(403, "<html><head><title>Just a moment...</title>").is_some());
        assert!(blocked_by(200, "<title>Robot or human?</title>").is_some());
        assert!(blocked_by(200, "<title>Shop</title><p>hi</p>").is_none());
    }
}
