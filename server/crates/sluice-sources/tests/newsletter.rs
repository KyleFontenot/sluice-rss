//! Parsing newsletter emails: fixtures modelled on Substack (a paid post,
//! HTML with trackers and redirect links), Buttondown (plain text) and a
//! double opt-in confirmation.

use sluice_sources::newsletter::{NoticeKind, parse_email};

const SUBSTACK: &[u8] = include_bytes!("fixtures/newsletters/substack_paid.eml");
const BUTTONDOWN: &[u8] = include_bytes!("fixtures/newsletters/buttondown_plain.eml");
const CONFIRMATION: &[u8] = include_bytes!("fixtures/newsletters/confirmation.eml");

#[test]
fn substack_paid_post() {
    let email = parse_email(SUBSTACK).expect("parses");
    assert_eq!(email.subject, "The week in platforms");
    assert_eq!(email.message_id, "20261221140000.3.abcdef@mg2.substack.com");
    assert_eq!(
        email.from_name.as_deref(),
        Some("Casey Newton from Platformer")
    );
    assert_eq!(
        email.from_address.as_deref(),
        Some("platformer@substack.com")
    );
    assert_eq!(email.list_id.as_deref(), Some("platformer.substack.com"));
    assert_eq!(email.list_name.as_deref(), Some("Platformer"));
    assert_eq!(email.date.as_deref(), Some("2026-12-21T14:00:00.000Z"));
    assert_eq!(email.notice, None);
    // The share link names the post.
    assert_eq!(
        email.web_url.as_deref(),
        Some("https://platformer.substack.com/p/the-week-in-platforms")
    );
    assert_eq!(email.entry_url(), email.web_url.clone().unwrap());
    assert_eq!(email.sender_key(), "platformer.substack.com");
    assert_eq!(
        email.channel_url(),
        "sluice:newsletter/platformer.substack.com"
    );
    assert_eq!(email.channel_title(), "Platformer");
    assert_eq!(
        email.site_url().as_deref(),
        Some("https://platformer.substack.com/")
    );
    assert_eq!(
        email.manage_url.as_deref(),
        Some("https://platformer.substack.com/account")
    );

    let c = &email.content;
    // The whole post is there.
    assert!(c.contains("Behind the paywall: the full analysis"), "{c}");
    assert!(c.contains("chart.png"), "{c}");
    // Trackers out.
    assert!(!c.contains("eotrx"), "{c}");
    assert!(!c.contains("email.mg2.substack.com/o/"), "{c}");
    assert!(!c.contains("<style") && !c.contains("color: red"), "{c}");
    // The redirect resolved, without its utm parameters.
    assert!(
        c.contains("href=\"https://www.theverge.com/2026/12/20/ai-policy\""),
        "{c}"
    );
    assert!(!c.contains("substack.com/redirect"), "{c}");
    // Unsubscribe link out; a manage link in the footer.
    assert!(!c.contains("UNSUBSECRET"), "{c}");
    assert!(!c.contains(">Unsubscribe<"), "{c}");
    // The email's own manage link stays (once); the footer names the sender.
    assert_eq!(c.matches("Manage subscription").count(), 1, "{c}");
    assert!(
        c.contains("<a href=\"https://platformer.substack.com/account\" rel=\"noopener noreferrer\">Manage subscription</a>"),
        "{c}"
    );
    assert!(c.contains("Received by email from Platformer"), "{c}");
    // No head text, no recipient sign-in token.
    assert!(c.trim_start().starts_with("<div>"), "{c}");
    assert!(!c.contains("SECRETTOKEN"), "{c}");
}

#[test]
fn buttondown_plain_text() {
    let email = parse_email(BUTTONDOWN).expect("parses");
    assert_eq!(email.subject, "Issue 12: Sourdough in winter");
    assert_eq!(email.from_name.as_deref(), Some("Jane's Notes"));
    assert_eq!(email.list_id, None);
    assert_eq!(email.sender_key(), "jane@buttondown.email");
    assert_eq!(email.channel_title(), "Jane's Notes");
    assert_eq!(email.date.as_deref(), Some("2026-12-20T14:30:00.000Z"));
    assert_eq!(
        email.web_url.as_deref(),
        Some("https://buttondown.com/jane/archive/issue-12-sourdough-in-winter/")
    );
    assert_eq!(email.site_url().as_deref(), Some("https://buttondown.com/"));
    assert_eq!(
        email.manage_url.as_deref(),
        Some("https://buttondown.com/jane/unsubscribe/abcd-efgh")
    );
    let c = &email.content;
    assert!(c.contains("<p>Hello friends,</p>"), "{c}");
    assert!(
        c.contains("Keep it near the oven &amp; feed the starter twice.<br>"),
        "{c}"
    );
    assert!(
        c.contains("<a href=\"https://janebakes.example/recipes/winter-loaf\""),
        "{c}"
    );
    // The view-in-browser and unsubscribe lines are gone from the text.
    assert!(!c.contains("View in browser"), "{c}");
    assert!(!c.contains("Unsubscribe:"), "{c}");
}

#[test]
fn confirmation_is_a_notice() {
    let email = parse_email(CONFIRMATION).expect("parses");
    assert_eq!(email.notice, Some(NoticeKind::Confirmation));
    // The confirm link is kept (that's what the user opens it for); the
    // pixel isn't.
    assert!(
        email
            .content
            .contains("https://buttondown.com/jane/confirm/0123-4567"),
        "{}",
        email.content
    );
    assert!(!email.content.contains("open/77.gif"), "{}", email.content);
}

#[test]
fn without_message_id_or_web_version() {
    let raw = b"From: Someone <a@news.example>\r\nSubject: Hi\r\n\r\nJust text.\r\n";
    let email = parse_email(raw).expect("parses");
    assert!(email.message_id.starts_with("sha256:"));
    assert_eq!(email.web_url, None);
    assert!(email.entry_url().starts_with("sluice:email/"));
    // Same bytes, same id.
    assert_eq!(parse_email(raw).unwrap().message_id, email.message_id);
    assert_eq!(parse_email(b""), None);
}
