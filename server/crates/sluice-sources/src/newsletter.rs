//! Newsletters received by email: turning a raw RFC 822 message into what a
//! newsletter channel and its entry need.
//!
//! The transport doesn't matter here (a Cloudflare Email Worker POSTing the
//! message today, perhaps a mailbox read over IMAP later): everything starts
//! from the raw bytes, in [`parse_email`].
//!
//! Cleanup, before the usual feed sanitiser runs:
//! - tracking pixels are dropped (1×1 or hidden images, known open-tracking
//!   addresses);
//! - tracked links are rewritten to their destination when it can be read
//!   from the link itself (Substack's `substack.com/redirect/2/<token>`, a
//!   redirector's `url=` parameter), and lose their `utm_*` parameters;
//! - "Unsubscribe" links are taken out of the text, and a small footer links
//!   to the sender's subscription page instead ("Manage subscription").
//!   Those links carry per-recipient secrets: fine in the user's own reader,
//!   never to be shown to anyone else.

use std::sync::LazyLock;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use mail_parser::{MessageParser, PartKind};
use regex::Regex;
use sha2::{Digest, Sha256};
use sluice_core::time;
use url::Url;

use crate::parse;

/// The prefix of a newsletter channel's address (its `feed_url`): the rest
/// is the sender key (the List-Id, else the From address).
pub const CHANNEL_URL_PREFIX: &str = "sluice:newsletter/";
/// The prefix of an entry's address when the email has no web version.
pub const ENTRY_URL_PREFIX: &str = "sluice:email/";

/// Mails that aren't posts: they go to the notice list, not to a Feed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeKind {
    /// "Confirm your subscription" (double opt-in).
    Confirmation,
    /// "Welcome to ...", "You're subscribed".
    Welcome,
    /// Sign-in links and one-time codes.
    Login,
}

impl NoticeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Confirmation => "confirmation",
            Self::Welcome => "welcome",
            Self::Login => "login",
        }
    }
}

/// What Sluice keeps of one email.
#[derive(Debug, Clone, PartialEq)]
pub struct Email {
    /// The Message-ID without angle brackets, else `sha256:<hex of the raw message>`.
    pub message_id: String,
    pub subject: String,
    pub from_name: Option<String>,
    /// Lower-cased.
    pub from_address: Option<String>,
    /// The List-Id's identifier, lower-cased (`name.substack.com`).
    pub list_id: Option<String>,
    /// The List-Id's display name.
    pub list_name: Option<String>,
    /// The Date header, in the stored format.
    pub date: Option<String>,
    /// The post on the web, when the email says where.
    pub web_url: Option<String>,
    /// The sender's subscription page (a "Manage subscription" link, else
    /// the http List-Unsubscribe address).
    pub manage_url: Option<String>,
    /// Sanitised HTML, with the footer.
    pub content: String,
    /// Set for confirmation, welcome and sign-in mails.
    pub notice: Option<NoticeKind>,
}

impl Email {
    /// What identifies the sender's channel: the List-Id, else the From address.
    pub fn sender_key(&self) -> String {
        self.list_id
            .clone()
            .or_else(|| self.from_address.clone())
            .unwrap_or_else(|| "unknown-sender".into())
    }

    /// The newsletter channel's address.
    pub fn channel_url(&self) -> String {
        format!("{CHANNEL_URL_PREFIX}{}", self.sender_key())
    }

    /// The channel's title: the List-Id's name, else the From name, else
    /// the From address.
    pub fn channel_title(&self) -> String {
        self.list_name
            .clone()
            .filter(|n| !n.trim().is_empty())
            .or_else(|| self.from_name.clone().filter(|n| !n.trim().is_empty()))
            .or_else(|| self.from_address.clone())
            .unwrap_or_else(|| self.sender_key())
    }

    /// The sender's web site: the host of the post's web version, else a
    /// Substack List-Id's host, else the From address's domain.
    pub fn site_url(&self) -> Option<String> {
        if let Some(url) = self.web_url.as_deref().and_then(|u| Url::parse(u).ok())
            && let Some(host) = url.host_str()
        {
            return Some(format!("{}://{host}/", url.scheme()));
        }
        if let Some(id) = &self.list_id
            && id.ends_with(".substack.com")
        {
            return Some(format!("https://{id}/"));
        }
        let domain = self.from_address.as_deref()?.rsplit_once('@')?.1;
        (!domain.is_empty()).then(|| format!("https://{domain}/"))
    }

    /// The entry's address: the web version, else a `sluice:` address
    /// (apps show no "open original" for those).
    pub fn entry_url(&self) -> String {
        self.web_url.clone().unwrap_or_else(|| {
            let hash = hex::encode(Sha256::digest(self.message_id.as_bytes()));
            format!("{ENTRY_URL_PREFIX}{}", &hash[..32])
        })
    }
}

/// Parses a raw RFC 822 message. `None` when it isn't one (no header at all).
pub fn parse_email(raw: &[u8]) -> Option<Email> {
    let message = MessageParser::new().parse(raw)?;
    if message.header_count() == 0 {
        return None;
    }

    let subject = message
        .subject()
        .map(collapse_whitespace)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "(no subject)".into());
    let from = message.from().and_then(|f| f.first());
    let from_name = from
        .and_then(|m| m.name())
        .map(collapse_whitespace)
        .filter(|n| !n.is_empty());
    let from_address = from
        .and_then(|m| m.address())
        .map(|a| a.trim().to_lowercase())
        .filter(|a| a.contains('@'));
    let (list_id, list_name) = list_id(&message);
    let message_id = message
        .message_id()
        .map(|id| {
            id.trim()
                .trim_start_matches('<')
                .trim_end_matches('>')
                .to_owned()
        })
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| format!("sha256:{}", hex::encode(Sha256::digest(raw))));
    let date = message.date().and_then(|d| {
        let ts = chrono::DateTime::from_timestamp(d.to_timestamp(), 0)?;
        // A clock far ahead would pin the post to the top: not past now.
        Some(time::format(ts.min(time::now())))
    });

    let list_post = http_list_header(message.list_post());
    let unsubscribe = http_list_header(message.list_unsubscribe());

    let mut text_view_online = None;
    let html = match message.html_body().next() {
        Some(part) if matches!(part.kind(), PartKind::Html) => {
            message.html_bodies().collect::<String>()
        }
        _ => {
            let text = message.text_bodies().collect::<Vec<_>>().join("\n\n");
            let (text, view_online) = strip_text_footer_lines(&text);
            text_view_online = view_online;
            text_to_html(&text)
        }
    };

    let notice = notice_kind(&subject);
    let mut cleaned = clean_html(&html, unsubscribe.as_deref());
    // The web version: List-Post when it's a web page, the page's canonical
    // link, a "View in browser" link, a post-looking link.
    let web_url = list_post
        .or(text_view_online)
        .or(cleaned.canonical.take())
        .or(cleaned.view_online.take())
        .or(cleaned.post_link.take())
        .map(|u| strip_tracking(&u));
    // The email's own "Manage subscription" link stays where it is; else the
    // footer links to the List-Unsubscribe page.
    let manage_in_text = cleaned.manage.is_some();
    let manage_url = cleaned.manage.take().or(unsubscribe);

    let base = web_url
        .as_deref()
        .and_then(|u| Url::parse(u).ok())
        .or_else(|| {
            let domain = from_address.as_deref()?.rsplit_once('@')?.1;
            Url::parse(&format!("https://{domain}/")).ok()
        })
        .unwrap_or_else(|| Url::parse("https://localhost/").expect("valid url"));
    let sender = list_name
        .clone()
        .or_else(|| from_name.clone())
        .or_else(|| from_address.clone())
        .unwrap_or_else(|| "the sender".into());
    let mut footer = format!("<hr><p><small>Received by email from {}", escape(&sender));
    if let Some(url) = manage_url.as_ref().filter(|_| !manage_in_text) {
        footer.push_str(&format!(
            " · <a href=\"{}\">Manage subscription</a>",
            escape(url)
        ));
    }
    footer.push_str("</small></p>");
    let content = parse::sanitize(&format!("{}{footer}", cleaned.html), &base);

    Some(Email {
        message_id,
        subject,
        from_name,
        from_address,
        list_id,
        list_name,
        date,
        web_url,
        manage_url,
        content,
        notice,
    })
}

/// The List-Id's identifier (lower-cased) and display name.
fn list_id(message: &mail_parser::Message<'_>) -> (Option<String>, Option<String>) {
    static ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<([^<>\s]+)>").unwrap());
    let Some(header) = message.headers().get("List-Id") else {
        return (None, None);
    };
    let raw = String::from_utf8_lossy(header.raw_value()).into_owned();
    let id = ID
        .captures(&raw)
        .map(|c| c[1].to_owned())
        .or_else(|| {
            let bare = raw.trim();
            (!bare.is_empty() && !bare.contains(char::is_whitespace)).then(|| bare.to_owned())
        })
        .map(|id| id.to_lowercase());
    let name = header
        .value()
        .as_address()
        .and_then(|a| a.first())
        .and_then(|m| m.name())
        .map(|n| collapse_whitespace(n.trim_matches('"')))
        .filter(|n| !n.is_empty())
        .or_else(|| {
            // An undecoded phrase before the <id>.
            let before = raw.split('<').next().unwrap_or("").trim().trim_matches('"');
            (!before.is_empty() && !before.contains("=?")).then(|| collapse_whitespace(before))
        });
    (id, name)
}

/// The first http(s) URL of an RFC 2369 list header (`<mailto:...>, <https://...>`).
fn http_list_header(list: Option<mail_parser::AddressList<'_>>) -> Option<String> {
    list?
        .mailboxes()
        .filter_map(|m| m.address())
        .map(|a| a.trim().trim_start_matches('<').trim_end_matches('>'))
        .find(|a| a.starts_with("https://") || a.starts_with("http://"))
        .map(str::to_owned)
}

/// Which notice a subject announces, if any.
pub fn notice_kind(subject: &str) -> Option<NoticeKind> {
    static CONFIRM: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)\b(confirm|verify|validate)\b.{0,40}\b(subscription|subscribe|e-?mail|address|account|sign[- ]?up)\b|\bplease confirm\b|\bconfirm your\b|\bdouble opt[- ]?in\b|\bactivate your (subscription|account)\b|\bone more step\b",
        )
        .unwrap()
    });
    static LOGIN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)\b(sign[- ]?in|log[- ]?in)\b.{0,30}\b(link|code)\b|\bmagic link\b|\bverification code\b|\bone[- ]time (code|password|passcode|link)\b|\bsecurity code\b|^\s*\d{4,8}\b.{0,30}\bcode\b|\bis your (code|verification code|login code)\b",
        )
        .unwrap()
    });
    static WELCOME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)^\W*(welcome to\b|welcome aboard\b|you'?re (now )?subscribed\b|you are (now )?subscribed\b|you'?re in\b|thanks?( you)? for (subscribing|signing up|joining)\b|subscription confirmed\b)",
        )
        .unwrap()
    });
    if LOGIN.is_match(subject) {
        Some(NoticeKind::Login)
    } else if CONFIRM.is_match(subject) {
        Some(NoticeKind::Confirmation)
    } else if WELCOME.is_match(subject) {
        Some(NoticeKind::Welcome)
    } else {
        None
    }
}

/// The email's HTML with trackers out and links cleaned, plus what was
/// learnt about the post on the way.
#[derive(Debug, Default)]
struct Cleaned {
    html: String,
    canonical: Option<String>,
    view_online: Option<String>,
    post_link: Option<String>,
    manage: Option<String>,
}

fn clean_html(html: &str, unsubscribe: Option<&str>) -> Cleaned {
    static ANCHOR: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?is)<a\b([^>]*)>(.*?)</a\s*>").unwrap());
    static IMG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)<img\b[^>]*>").unwrap());
    static CANONICAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?is)<link\b[^>]*\brel\s*=\s*["']?canonical\b[^>]*>|<meta\b[^>]*\bproperty\s*=\s*["']?og:url\b[^>]*>"#)
            .unwrap()
    });
    static VIEW_ONLINE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)\b(view|read|open|see)\b.{0,30}\b(in (your |a |the )?(web )?browser|online|on the web|on (the )?web(site)?|on substack|on our (web)?site)\b",
        )
        .unwrap()
    });
    static MANAGE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\bmanage (your )?(subscription|preferences|email|e-mail)|\b(email|e-mail|subscription) (preferences|settings)\b|\bupdate (your )?preferences\b")
            .unwrap()
    });
    static UNSUBSCRIBE_TEXT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^\W*(click here to )?(unsubscribe|opt[- ]out)\b").unwrap()
    });

    let mut out = Cleaned {
        canonical: CANONICAL.find_iter(html).find_map(|m| {
            let tag = m.as_str();
            attr(tag, "href")
                .or_else(|| attr(tag, "content"))
                .filter(|u| is_web_url(u))
        }),
        ..Cleaned::default()
    };

    static HEAD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?is)<head\b.*?</head\s*>|<title\b.*?</title\s*>").unwrap());
    let html = HEAD.replace_all(html, "");
    let without_pixels = IMG.replace_all(&html, |caps: &regex::Captures| {
        if is_tracking_pixel(&caps[0]) {
            String::new()
        } else {
            caps[0].to_owned()
        }
    });

    let html = ANCHOR.replace_all(&without_pixels, |caps: &regex::Captures| {
        let attrs = &caps[1];
        let inner = &caps[2];
        let Some(href) = attr(attrs, "href") else {
            return caps[0].to_owned();
        };
        let target = decode_redirect(&href).unwrap_or_else(|| href.clone());
        let target = if is_web_url(&target) {
            strip_tracking(&strip_login_token(&target))
        } else {
            target
        };
        let text = plain(inner);

        let is_unsubscribe = UNSUBSCRIBE_TEXT.is_match(&text)
            || unsubscribe.is_some_and(|u| u == href || u == target)
            || href.to_ascii_lowercase().contains("/unsubscribe");
        if is_unsubscribe {
            return String::new();
        }
        if out.manage.is_none() && MANAGE.is_match(&text) && is_web_url(&target) {
            out.manage = Some(target.clone());
        }
        if is_web_url(&target) {
            if out.view_online.is_none() && text.len() < 80 && VIEW_ONLINE.is_match(&text) {
                out.view_online = Some(target.clone());
            }
            if out.post_link.is_none()
                && let Some(post) = post_url(&target)
            {
                out.post_link = Some(post);
            }
        }
        if target == href {
            return caps[0].to_owned();
        }
        format!("<a{}>{inner}</a>", replace_attr(attrs, "href", &target))
    });
    out.html = html.into_owned();
    out
}

/// An attribute's value in a tag (entities `&amp;` and `&quot;` decoded).
fn attr(tag: &str, name: &str) -> Option<String> {
    let re = Regex::new(&format!(
        r#"(?is)(?:^|\s){}\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))"#,
        regex::escape(name)
    ))
    .ok()?;
    let caps = re.captures(tag)?;
    let value = caps.get(1).or(caps.get(2)).or(caps.get(3))?.as_str();
    Some(decode_entities(value.trim()))
}

/// The tag's attributes with `name` set to `value`.
fn replace_attr(attrs: &str, name: &str, value: &str) -> String {
    let re = Regex::new(&format!(
        r#"(?is)(^|\s){}\s*=\s*(?:"[^"]*"|'[^']*'|[^\s>]+)"#,
        regex::escape(name)
    ))
    .expect("valid regex");
    let quoted = format!("{name}=\"{}\"", escape(value));
    re.replace(attrs, |c: &regex::Captures| format!("{}{quoted}", &c[1]))
        .into_owned()
}

fn decode_entities(text: &str) -> String {
    text.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ")
        .replace("&#x3D;", "=")
        .replace("&#61;", "=")
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// The visible text of an HTML fragment, whitespace collapsed.
fn plain(html: &str) -> String {
    static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<[^>]*>").unwrap());
    collapse_whitespace(&decode_entities(&TAG.replace_all(html, " ")))
}

fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_web_url(url: &str) -> bool {
    Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.host().is_some())
}

/// Open-tracking images: 1×1 or hidden images, and known tracking addresses.
fn is_tracking_pixel(tag: &str) -> bool {
    static TRACKER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)eotrx\.substackcdn\.com|/track/open|/wf/open|/open\.(gif|png|php|aspx)|/pixel(\.gif|\.png|/|\?)|/o\.gif|/t\.gif|/e/o/|/ss/o/|/email/open|mailtrack|email-open|/beacon[/.?]|list-manage\.com/track|/trk/open|\bopen\.convertkit",
        )
        .unwrap()
    });
    let tiny = |name: &str| {
        attr(tag, name).is_some_and(|v| {
            let digits: String = v.trim().chars().take_while(char::is_ascii_digit).collect();
            digits.parse::<u32>().is_ok_and(|n| n <= 1)
        })
    };
    if tiny("width") || tiny("height") {
        return true;
    }
    if let Some(style) = attr(tag, "style") {
        let style: String = style
            .to_ascii_lowercase()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        if style.contains("display:none")
            || style.contains("width:1px")
            || style.contains("height:1px")
            || style.contains("width:0")
            || style.contains("height:0")
        {
            return true;
        }
    }
    attr(tag, "src").is_some_and(|src| TRACKER.is_match(&src))
}

/// The destination of a tracked link, when the link itself says where it
/// goes: Substack's `/redirect/2/<token>` (a signed token whose payload
/// holds the address under `e`), or a redirector's `url=`-like parameter.
pub fn decode_redirect(href: &str) -> Option<String> {
    let url = Url::parse(href).ok()?;
    let host = url.host_str()?.to_ascii_lowercase();
    let path = url.path();
    if (host == "substack.com" || host.ends_with(".substack.com"))
        && let Some(token) = path.strip_prefix("/redirect/2/")
    {
        let payload = token.split('.').next()?;
        let bytes = URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?;
        let json: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
        let target = json.get("e")?.as_str()?;
        return is_web_url(target).then(|| target.to_owned());
    }
    let lower = path.to_ascii_lowercase();
    if lower.contains("redirect") || lower.contains("click") || lower.contains("track") {
        for (k, v) in url.query_pairs() {
            if matches!(
                k.as_ref(),
                "url" | "u" | "redirect" | "redirect_url" | "target" | "dest" | "destination"
            ) && is_web_url(&v)
            {
                return Some(v.into_owned());
            }
        }
    }
    None
}

/// Substack's app links carry a sign-in token for the recipient: drop it
/// (the link still opens the post, after signing in).
fn strip_login_token(url: &str) -> String {
    let Ok(mut parsed) = Url::parse(url) else {
        return url.to_owned();
    };
    let substack = parsed
        .host_str()
        .is_some_and(|h| h == "substack.com" || h.ends_with(".substack.com"));
    if !substack || !parsed.query_pairs().any(|(k, _)| k == "token") {
        return url.to_owned();
    }
    let kept: Vec<(String, String)> = parsed
        .query_pairs()
        .filter(|(k, _)| k != "token")
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    if kept.is_empty() {
        parsed.set_query(None);
    } else {
        parsed.query_pairs_mut().clear().extend_pairs(kept);
    }
    parsed.to_string()
}

/// The URL without `utm_*` parameters; a Substack-style post URL (`/p/slug`)
/// loses its whole query (sharing and recipient tokens).
pub fn strip_tracking(url: &str) -> String {
    let Ok(mut parsed) = Url::parse(url) else {
        return url.to_owned();
    };
    if post_path(&parsed) {
        parsed.set_query(None);
        return parsed.to_string();
    }
    let kept: Vec<(String, String)> = parsed
        .query_pairs()
        .filter(|(k, _)| !k.to_ascii_lowercase().starts_with("utm_"))
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    if kept.len() == parsed.query_pairs().count() {
        return url.to_owned();
    }
    if kept.is_empty() {
        parsed.set_query(None);
    } else {
        parsed.query_pairs_mut().clear().extend_pairs(kept);
    }
    parsed.to_string()
}

fn post_path(url: &Url) -> bool {
    let mut segments = url.path_segments().into_iter().flatten();
    segments.next() == Some("p") && segments.next().is_some_and(|s| !s.is_empty())
}

/// A Substack-style post URL (`https://name.substack.com/p/slug`,
/// `https://open.substack.com/pub/name/p/slug`, a custom domain's `/p/slug`).
fn post_url(url: &str) -> Option<String> {
    let parsed = Url::parse(url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host == "open.substack.com" {
        let segs: Vec<&str> = parsed.path_segments()?.collect();
        if let ["pub", name, "p", slug, ..] = segs.as_slice()
            && !name.is_empty()
            && !slug.is_empty()
        {
            return Some(format!("https://{name}.substack.com/p/{slug}"));
        }
        return None;
    }
    if host == "substack.com" || host.starts_with("email.") {
        return None;
    }
    if post_path(&parsed) {
        let mut clean = parsed.clone();
        clean.set_query(None);
        clean.set_fragment(None);
        let mut segs: Vec<String> = clean.path_segments()?.take(2).map(str::to_owned).collect();
        // `/p/slug/comments` and the like: the post itself.
        segs.truncate(2);
        clean.set_path(&format!("/{}", segs.join("/")));
        return Some(clean.to_string());
    }
    None
}

/// Takes "View in browser: <url>" and "Unsubscribe: <url>" lines out of a
/// plain-text email; returns the text and the web version's address.
fn strip_text_footer_lines(text: &str) -> (String, Option<String>) {
    static VIEW: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^\W*(view|read|open)\b.{0,30}\b(browser|online|on the web|on web)\b\W*(https?://\S+)\s*$")
            .unwrap()
    });
    static UNSUBSCRIBE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^\W*(to )?(unsubscribe|opt[- ]out)\b.{0,40}https?://\S+\s*$").unwrap()
    });
    let mut view_online = None;
    let kept: Vec<&str> = text
        .lines()
        .filter(|line| {
            if let Some(c) = VIEW.captures(line) {
                if view_online.is_none() && is_web_url(&c[3]) {
                    view_online = Some(c[3].to_owned());
                }
                return false;
            }
            !UNSUBSCRIBE.is_match(line)
        })
        .collect();
    (kept.join("\n"), view_online)
}

/// Plain text as HTML: paragraphs at blank lines, line breaks kept, web
/// addresses linked.
pub fn text_to_html(text: &str) -> String {
    static LINK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"https?://[^\s<>"')\]]+"#).unwrap());
    let text = text.replace("\r\n", "\n");
    let mut html = String::new();
    for para in text.split("\n\n").map(str::trim).filter(|p| !p.is_empty()) {
        let escaped = escape(para);
        let linked = LINK.replace_all(&escaped, |c: &regex::Captures| {
            let url = c[0].trim_end_matches(['.', ',', ';', ':']);
            let rest = &c[0][url.len()..];
            format!("<a href=\"{url}\">{url}</a>{rest}")
        });
        html.push_str("<p>");
        html.push_str(&linked.replace('\n', "<br>"));
        html.push_str("</p>\n");
    }
    html
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notices_by_subject() {
        assert_eq!(
            notice_kind("Confirm your subscription to Platformer"),
            Some(NoticeKind::Confirmation)
        );
        assert_eq!(
            notice_kind("Please verify your email address"),
            Some(NoticeKind::Confirmation)
        );
        assert_eq!(
            notice_kind("Your sign-in link for Substack"),
            Some(NoticeKind::Login)
        );
        assert_eq!(notice_kind("483920 is your code"), Some(NoticeKind::Login));
        assert_eq!(
            notice_kind("Welcome to Money Stuff"),
            Some(NoticeKind::Welcome)
        );
        assert_eq!(notice_kind("The week in AI policy"), None);
        assert_eq!(notice_kind("Why we should welcome to new ideas"), None);
    }

    #[test]
    fn substack_redirects_decode() {
        let payload = URL_SAFE_NO_PAD
            .encode(br#"{"e":"https://example.com/story?utm_source=substack","p":1,"u":42}"#);
        let href = format!("https://substack.com/redirect/2/{payload}.c2lnbmF0dXJl?j=abc");
        assert_eq!(
            decode_redirect(&href).as_deref(),
            Some("https://example.com/story?utm_source=substack")
        );
        assert_eq!(
            strip_tracking("https://example.com/story?utm_source=substack&id=3"),
            "https://example.com/story?id=3"
        );
        // An opaque redirect stays as it is.
        assert_eq!(
            decode_redirect("https://substack.com/redirect/8c7d8e4f-uuid?j=eyJ"),
            None
        );
    }

    #[test]
    fn post_urls() {
        assert_eq!(
            post_url("https://open.substack.com/pub/platformer/p/the-week?r=abc&utm_campaign=post")
                .as_deref(),
            Some("https://platformer.substack.com/p/the-week")
        );
        assert_eq!(
            post_url("https://www.platformer.news/p/the-week/comments?token=x").as_deref(),
            Some("https://www.platformer.news/p/the-week")
        );
        assert_eq!(post_url("https://substack.com/app-link/post?id=3"), None);
    }

    #[test]
    fn pixels() {
        assert!(is_tracking_pixel(
            r#"<img src="https://x.example/a.gif" width="1" height="1">"#
        ));
        assert!(is_tracking_pixel(
            r#"<img src="https://eotrx.substackcdn.com/open?token=abc" alt="">"#
        ));
        assert!(is_tracking_pixel(
            r#"<img style="display: none" src="https://x.example/a.png">"#
        ));
        assert!(!is_tracking_pixel(
            r#"<img src="https://substackcdn.com/image/fetch/w_1456/chart.png" width="1200">"#
        ));
    }

    #[test]
    fn plain_text_becomes_paragraphs_with_links() {
        let html = text_to_html("Hello <you>.\r\n\r\nRead https://example.com/a.\nBye");
        assert_eq!(
            html,
            "<p>Hello &lt;you&gt;.</p>\n<p>Read <a href=\"https://example.com/a\">https://example.com/a</a>.<br>Bye</p>\n"
        );
    }
}
