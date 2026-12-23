//! World news channels: stories from fixture articles, updated in place,
//! with and without AI.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use sluice_channels::FetchedPost;
use sluice_sources::Engine;
use sluice_sources::worldnews::{BoxFuture, StoryAi, StoryArticle, Synthesis};
use sluice_store::{Channel, Entry, EntryFilter, Store};

/// Fixture articles (four events covered by 3 to 8 outlets, unrelated
/// ones) and the rest of the same days' articles, as fetched posts; the
/// newest an hour ago.
fn posts() -> Vec<(FetchedPost, String)> {
    let mut raw: Vec<serde_json::Value> = serde_json::from_str(include_str!(
        "../../sluice-channels/tests/fixtures/worldnews_articles.json"
    ))
    .unwrap();
    let background: Vec<serde_json::Value> = serde_json::from_str(include_str!(
        "../../sluice-channels/tests/fixtures/worldnews_background.json"
    ))
    .unwrap();
    for mut b in background {
        b["event"] = "background".into();
        raw.push(b);
    }
    let newest = raw
        .iter()
        .map(|a| a["published"].as_i64().unwrap())
        .max()
        .unwrap();
    let shift = chrono::Utc::now().timestamp() - 3600 - newest;
    raw.into_iter()
        .map(|a| {
            let published = chrono::DateTime::from_timestamp(a["published"].as_i64().unwrap() + shift, 0)
                .unwrap();
            let post: FetchedPost = serde_json::from_value(serde_json::json!({
                "guid": a["key"],
                "url": a["url"],
                "title": a["title"],
                "author": null,
                "content_html": a["text"],
                "published": published,
                "engagement": null,
                "score": null,
                "comments_url": null,
                "enclosures": [],
                "image": null,
                "origin": format!("{}/{}", a["outlet"].as_str().unwrap(), a["region"].as_str().unwrap()),
            }))
            .unwrap();
            (post, a["event"].as_str().unwrap().to_owned())
        })
        .collect()
}

async fn setup(config: serde_json::Value) -> (Store, Arc<Engine>, Channel) {
    let store = Store::open_in_memory().await.unwrap();
    let user = store.create_user("kyle", "x", true).await.unwrap();
    let engine = Engine::new(
        store.clone(),
        30,
        2,
        sluice_net::FetchPolicy::unrestricted(),
    )
    .unwrap();
    let channel = store
        .create_typed_channel(
            user.id,
            "sluice:#worldnews:test",
            Some("World News"),
            None,
            "worldnews",
            Some(&config.to_string()),
        )
        .await
        .unwrap();
    (store, engine, channel)
}

async fn entries(store: &Store, channel: &Channel) -> Vec<Entry> {
    let filter = EntryFilter {
        channel_id: Some(channel.id),
        ..EntryFilter::default()
    };
    store.entries(channel.user_id, &filter).await.unwrap().1
}

#[tokio::test]
async fn stories_without_ai_update_in_place() {
    let (store, engine, channel) = setup(serde_json::json!({})).await;
    let mut all = posts();
    all.sort_by_key(|(p, _)| p.published);
    // The first poll misses the last four Red Cross articles.
    let late: Vec<String> = all
        .iter()
        .filter(|(_, e)| e == "redcross")
        .map(|(p, _)| p.guid.clone())
        .rev()
        .take(4)
        .collect();
    let first: Vec<FetchedPost> = all
        .iter()
        .filter(|(p, _)| !late.contains(&p.guid))
        .map(|(p, _)| p.clone())
        .collect();
    let later: Vec<FetchedPost> = all
        .iter()
        .filter(|(p, _)| late.contains(&p.guid))
        .map(|(p, _)| p.clone())
        .collect();

    engine.ingest_worldnews(&channel, &first).await.unwrap();
    let before = entries(&store, &channel).await;
    assert!(!before.is_empty());
    let red_cross = before
        .iter()
        .find(|e| e.content.contains("Red Cross"))
        .expect("Red Cross story after the first poll")
        .clone();

    // The same articles again change nothing.
    let again = engine.ingest_worldnews(&channel, &first).await.unwrap();
    assert_eq!(again.inserted, 0);

    // More outlets report: the story's entry is updated, not duplicated.
    let mut both = first.clone();
    both.extend(later);
    engine.ingest_worldnews(&channel, &both).await.unwrap();
    let after = entries(&store, &channel).await;
    let rc: Vec<&Entry> = after
        .iter()
        .filter(|e| e.content.contains("Red Cross HQ"))
        .collect();
    assert_eq!(
        rc.len(),
        1,
        "one Red Cross story: {:?}",
        after.iter().map(|e| &e.title).collect::<Vec<_>>()
    );
    assert_eq!(rc[0].id, red_cross.id);
    assert!(rc[0].engagement.unwrap() > red_cross.engagement.unwrap());
    let stories = store.stories_by_entry(&[rc[0].id]).await.unwrap();
    let (story, members) = &stories[&rc[0].id];
    assert!(story.update_count >= 1);
    assert_eq!(members.len(), 9);
    assert_eq!(story.outlets_count, 8);

    // One entry per multi-outlet story: each event once.
    for event in [
        "Maradona",
        "Red Cross HQ",
        "Jarrod Agen",
        "measles elimination",
    ] {
        let n = after.iter().filter(|e| e.content.contains(event)).count();
        assert_eq!(
            n,
            1,
            "{event}: {:?}",
            after.iter().map(|e| &e.title).collect::<Vec<_>>()
        );
    }
    for e in &after {
        assert!(e.guid.starts_with("story:"));
        assert!(e.skip_ai);
        assert!(e.content.contains("<h3>Coverage</h3>"));
        assert!(e.content.contains("Also covered by:"));
        assert!(e.prominence >= 1);
    }
    // The broadest story is a top story.
    assert_eq!(rc[0].prominence, 3);
    assert!(rc[0].author.as_deref().unwrap().contains("more"));
}

#[derive(Default)]
struct FakeAi {
    same: AtomicUsize,
    synth: AtomicUsize,
}

impl StoryAi for FakeAi {
    fn available(&self, _: i64) -> BoxFuture<'_, bool> {
        Box::pin(async { true })
    }
    fn same_event(&self, _: i64, _: StoryArticle, _: StoryArticle) -> BoxFuture<'_, Option<bool>> {
        self.same.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Some(false) })
    }
    fn synthesize(&self, _: i64, articles: Vec<StoryArticle>) -> BoxFuture<'_, Option<Synthesis>> {
        self.synth.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            Some(Synthesis {
                headline: Some(format!("Neutral headline from {} articles", articles.len())),
                summary: "What happened.\n\nWho says what.".into(),
            })
        })
    }
}

#[tokio::test]
async fn ai_synthesis_and_call_limits() {
    let (store, engine, channel) = setup(serde_json::json!({ "summarize": true })).await;
    let ai = Arc::new(FakeAi::default());
    engine.set_story_ai(ai.clone());
    let all: Vec<FetchedPost> = posts().into_iter().map(|(p, _)| p).collect();
    // Subscribing (the first fetch) goes without the AI.
    engine.ingest_typed(&channel, &all, true).await.unwrap();
    assert_eq!(
        ai.same.load(Ordering::SeqCst) + ai.synth.load(Ordering::SeqCst),
        0
    );
    // The next poll writes syntheses.
    engine.ingest_typed(&channel, &all, false).await.unwrap();
    assert!(ai.same.load(Ordering::SeqCst) <= sluice_sources::worldnews::SAME_EVENT_CALLS_PER_POLL);
    assert_eq!(
        ai.synth.load(Ordering::SeqCst),
        sluice_sources::worldnews::SYNTHESES_PER_POLL
    );
    let es = entries(&store, &channel).await;
    let summarized: Vec<&Entry> = es
        .iter()
        .filter(|e| e.title.starts_with("Neutral headline"))
        .collect();
    assert_eq!(summarized.len(), 3);
    for e in &summarized {
        assert!(
            e.content
                .starts_with("<p>What happened.</p><p>Who says what.</p><h3>Coverage</h3>")
        );
    }
    // Later polls synthesise the rest; then nothing is out of date.
    let stories = entries(&store, &channel).await.len();
    for _ in 0..stories {
        engine.ingest_worldnews(&channel, &all).await.unwrap();
    }
    let calls = ai.synth.load(Ordering::SeqCst);
    assert_eq!(calls, stories, "one synthesis per story");
    assert!(
        entries(&store, &channel)
            .await
            .iter()
            .all(|e| e.title.starts_with("Neutral headline"))
    );

    // Summaries off: the AI synthesis isn't shown.
    let (store, engine, channel) = setup(serde_json::json!({ "summarize": false })).await;
    let ai = Arc::new(FakeAi::default());
    engine.set_story_ai(ai.clone());
    engine.ingest_worldnews(&channel, &all).await.unwrap();
    assert_eq!(ai.synth.load(Ordering::SeqCst), 0);
    assert!(
        entries(&store, &channel)
            .await
            .iter()
            .all(|e| !e.title.starts_with("Neutral"))
    );
}

/// A subscribe and the scheduler's first check can ingest the same
/// articles at once: the stories are still made once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_polls_make_each_story_once() {
    let (store, engine, channel) = setup(serde_json::json!({})).await;
    let all: Vec<FetchedPost> = posts().into_iter().map(|(p, _)| p).collect();
    let (a, b) = tokio::join!(
        engine.ingest_worldnews(&channel, &all),
        engine.ingest_worldnews(&channel, &all)
    );
    a.unwrap();
    b.unwrap();
    let list = entries(&store, &channel).await;
    let mut titles: Vec<&str> = list.iter().map(|e| e.title.as_str()).collect();
    let n = titles.len();
    titles.sort_unstable();
    titles.dedup();
    assert_eq!(titles.len(), n, "a story was made twice: {titles:?}");
    assert!(n >= 4, "{n} stories");
}
