//! The ingest pipeline end to end: rules, stale-on-arrival, full text, dedup
//! across feeds, retention and log compaction.

use axum::Router;
use axum::http::header;
use axum::response::{Html, IntoResponse};
use axum::routing::get;
use sluice_sources::Engine;
use sluice_store::{EntryFilter, EntryStatus, NewRule, Retention, RetentionScope, Store};

fn feed_a(base: &str) -> String {
    format!(
        r#"<?xml version="1.0"?><rss version="2.0"><channel>
<title>Shop Notes</title><link>{base}/</link>
<item><title>Apple announces new keyboards at the event today</title><link>{base}/story?utm_source=shopnotes</link><guid>a1</guid><description>Keyboards!</description></item>
<item><title>Sponsored: buy this amazing standing desk now</title><link>{base}/ad</link><guid>a2</guid><description>Buy</description></item>
<item><title>Restoring old hand planes</title><link>{base}/planes</link><guid>a3</guid><pubDate>Tue, 03 Mar 2020 10:00:00 GMT</pubDate><description>Notes on hand planes</description></item>
<item><title>Dovetails, a teaser</title><link>{base}/article</link><guid>a4</guid><description>Read more on the site.</description></item>
</channel></rss>"#
    )
}

fn feed_b(base: &str) -> String {
    format!(
        r#"<?xml version="1.0"?><rss version="2.0"><channel>
<title>Gadget Wire</title><link>{base}/</link>
<item><title>Apple announces NEW keyboards at the event today!</title><link>{base}/story#top</link><guid>b1</guid><description>Same story</description></item>
<item><title>Something else entirely happened this week</title><link>{base}/other</link><guid>b2</guid><description>Other</description></item>
</channel></rss>"#
    )
}

const ARTICLE: &str = r#"<!doctype html><html><head><title>Dovetails</title></head><body>
<nav><a href="/">Home</a></nav><article><h1>Cutting dovetails by hand</h1>
<p>Dovetail joints are the classic way to join drawer sides. This guide walks through marking,
sawing and chopping, with tips on keeping the saw on the line and paring to a crisp baseline.</p>
<p>Mark the tails first with a marking gauge set to the thickness of the pin board. Then lay out
the angles with a dovetail marker and saw on the waste side of each line.</p>
<p>Chop the waste with a chisel from both faces, then transfer the tails to the pin board.</p>
</article></body></html>"#;

async fn serve() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (a, b) = (feed_a(&base), feed_b(&base));
    let rss = |body: String| async move {
        ([(header::CONTENT_TYPE, "application/rss+xml")], body).into_response()
    };
    let app = Router::new()
        .route("/a.xml", get(move || rss(a.clone())))
        .route("/b.xml", get(move || rss(b.clone())))
        .route("/article", get(|| async { Html(ARTICLE) }));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    base
}

fn rule(name: &str, field: &str, match_type: &str, pattern: &str, action: &str) -> NewRule {
    NewRule {
        name: name.into(),
        enabled: true,
        channel_id: None,
        feed_id: None,
        field: field.into(),
        match_type: match_type.into(),
        pattern: pattern.into(),
        action: action.into(),
        position: 0,
    }
}

#[tokio::test]
async fn pipeline_end_to_end() {
    let base = serve().await;
    let store = Store::open_in_memory().await.unwrap();
    let user = store.create_user("kyle", "x", true).await.unwrap();
    let uid = user.id;
    for r in [
        rule("No ads", "title", "contains", "sponsored", "mute"),
        rule("Teasers", "title", "contains", "teaser", "full_text"),
        rule("Planes", "content", "regex", r"hand\s+planes?", "boost"),
    ] {
        store.create_rule(uid, &r).await.unwrap();
    }
    let engine = Engine::new(
        store.clone(),
        30,
        2,
        sluice_net::FetchPolicy::unrestricted(),
    )
    .unwrap();

    let a = engine
        .subscribe(uid, &format!("{base}/a.xml"), &[], None)
        .await
        .unwrap();
    let (_, visible) = store.entries(uid, &EntryFilter::default()).await.unwrap();
    let by_guid = |guid: &str| visible.iter().find(|e| e.guid == guid).cloned();
    assert_eq!(visible.len(), 3, "the sponsored post is hidden");

    // Muted by rule: in the Filtered bin with the reason.
    let filtered = store
        .entries(
            uid,
            &EntryFilter {
                filtered: Some(true),
                ..EntryFilter::default()
            },
        )
        .await
        .unwrap()
        .1;
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].filtered_reason.as_deref(), Some("Rule: No ads"));
    assert_eq!(filtered[0].status(), EntryStatus::Removed);

    // Published years ago: stored as read on subscribe, and boosted by rule.
    let planes = by_guid("a3").unwrap();
    assert_eq!(planes.status(), EntryStatus::Read);
    assert_eq!(planes.score, sluice_sources::rules::SCORE_STEP);

    // The teaser was replaced by the article.
    let teaser = store.entry(uid, by_guid("a4").unwrap().id).await.unwrap();
    assert!(teaser.full_text_at.is_some(), "full text fetched");
    assert!(teaser.content.contains("marking gauge"));

    // The same story from another feed, with different tracking and case, is
    // stored as a duplicate of the first.
    engine
        .subscribe(uid, &format!("{base}/b.xml"), &[], None)
        .await
        .unwrap();
    let (_, all) = store
        .entries(
            uid,
            &EntryFilter {
                statuses: vec![EntryStatus::Unread, EntryStatus::Read, EntryStatus::Removed],
                ..EntryFilter::default()
            },
        )
        .await
        .unwrap();
    let original = all.iter().find(|e| e.guid == "a1").unwrap();
    let dup = all.iter().find(|e| e.guid == "b1").unwrap();
    assert_eq!(dup.duplicate_of, Some(original.id));
    assert_eq!(dup.status(), EntryStatus::Removed);
    let other = all.iter().find(|e| e.guid == "b2").unwrap();
    assert_eq!(other.status(), EntryStatus::Unread);
    let sources = store.duplicate_sources(&[original.id]).await.unwrap();
    assert_eq!(sources[&original.id], vec![dup.channel_id]);

    // A refresh finds nothing new and doesn't undo the full text.
    engine
        .refresh(&store.channel(uid, a.id).await.unwrap())
        .await;
    let teaser_again = store.entry(uid, teaser.id).await.unwrap();
    assert!(teaser_again.content.contains("marking gauge"));

    // Retention: keep only the newest visible entry of feed A. Starred
    // entries are kept regardless.
    store
        .set_entries_state(uid, &[original.id], None, Some(true))
        .await
        .unwrap();
    store
        .set_retention(
            uid,
            RetentionScope::Channel(a.id),
            Retention {
                keep_last: Some(1),
                ..Retention::default()
            },
        )
        .await
        .unwrap();
    let report = engine.maintain().await.unwrap();
    assert_eq!(report.prune.removed, 1, "{report:?}");
    let (_, left) = store
        .entries(
            uid,
            &EntryFilter {
                channel_id: Some(a.id),
                ..EntryFilter::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(left.len(), 2, "the newest plus the starred one");
    let pruned = store.entry(uid, planes.id).await.unwrap();
    assert!(pruned.pruned_at.is_some());
    assert!(pruned.content.is_empty());
    assert!(report.log_rows_compacted > 0);

    // A pruned entry is never delivered again, even though the feed still lists it.
    engine
        .refresh(&store.channel(uid, a.id).await.unwrap())
        .await;
    assert_eq!(
        store.entry(uid, planes.id).await.unwrap().status(),
        EntryStatus::Removed
    );
}

#[tokio::test]
async fn full_text_on_demand_keeps_better_feed_text() {
    let base = serve().await;
    let store = Store::open_in_memory().await.unwrap();
    let user = store.create_user("kyle", "x", true).await.unwrap();
    let engine = Engine::new(
        store.clone(),
        30,
        2,
        sluice_net::FetchPolicy::unrestricted(),
    )
    .unwrap();
    engine
        .subscribe(user.id, &format!("{base}/b.xml"), &[], None)
        .await
        .unwrap();
    let (_, entries) = store
        .entries(user.id, &EntryFilter::default())
        .await
        .unwrap();
    // /other doesn't exist (404): the error is reported and content is untouched.
    let other = entries.iter().find(|e| e.guid == "b2").unwrap();
    assert!(engine.full_text(user.id, other.id).await.is_err());
    assert_eq!(
        store.entry(user.id, other.id).await.unwrap().content,
        other.content
    );
}
