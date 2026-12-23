//! YouTube videos: the video fields of entries, the lookup backlog, and
//! channels set to leave Shorts out (the watch-page parsing itself is tested
//! in `sluice_channels::video` against trimmed real pages).

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};
use sluice_channels::FetchedPost;
use sluice_store::{Channel, EntryStatus};

use crate::tests::TestApp;

struct Ctx {
    t: TestApp,
    bearer: String,
}

impl Ctx {
    async fn new() -> Self {
        let t = TestApp::new().await;
        let bearer = format!("Bearer {}", t.token().await);
        Self { t, bearer }
    }

    async fn call(&self, method: Method, uri: &str, body: Value) -> (StatusCode, Value) {
        let auth = [("authorization", self.bearer.as_str())];
        self.t.json(method, uri, &auth, body).await
    }

    async fn youtube_channel(&self) -> Channel {
        let config = json!({"target": {"type": "channel", "id": "UCX6OQ3DkcsbYNE6H8uQQuVA"}});
        self.t
            .store
            .create_typed_channel(
                1,
                "https://www.youtube.com/channel/UCX6OQ3DkcsbYNE6H8uQQuVA#youtube:target.id=UCX6OQ3DkcsbYNE6H8uQQuVA&target.type=channel",
                Some("MrBeast"),
                Some("https://www.youtube.com/channel/UCX6OQ3DkcsbYNE6H8uQQuVA"),
                "youtube",
                Some(&config.to_string()),
            )
            .await
            .unwrap()
    }

    async fn ingest(&self, channel: &Channel, posts: &[FetchedPost]) {
        let channel = self.t.store.channel(1, channel.id).await.unwrap();
        self.t
            .engine
            .ingest_typed(&channel, posts, false)
            .await
            .unwrap();
    }

    /// Entries of the channel by guid: (id, JSON).
    async fn entries(&self, channel: &Channel, filtered: bool) -> Vec<Value> {
        let (_, list) = self
            .call(
                Method::GET,
                &format!(
                    "/api/v1/entries?channel_id={}{}",
                    channel.id,
                    if filtered { "&filtered=true" } else { "" }
                ),
                Value::Null,
            )
            .await;
        list["entries"].as_array().unwrap().clone()
    }
}

/// A post as the YouTube feed gives it: Shorts are linked as `/shorts/<id>`.
fn video(id: &str, short: bool) -> FetchedPost {
    let url = if short {
        format!("https://www.youtube.com/shorts/{id}")
    } else {
        format!("https://www.youtube.com/watch?v={id}")
    };
    serde_json::from_value(json!({
        "guid": format!("yt:video:{id}"),
        "url": url,
        "title": format!("Video {id}"),
        "author": "MrBeast",
        "content_html": "<p>Watch this. More at https://example.com/more</p>",
        "published": "2026-12-20T10:00:00Z",
        "engagement": 1000.0,
        "score": 7.0,
        "comments_url": null,
        "enclosures": [],
        "image": format!("https://i4.ytimg.com/vi/{id}/hqdefault.jpg"),
    }))
    .unwrap()
}

fn by_title<'a>(entries: &'a [Value], title: &str) -> &'a Value {
    entries
        .iter()
        .find(|e| e["title"] == title)
        .unwrap_or_else(|| panic!("no {title} in {entries:?}"))
}

#[tokio::test]
async fn entries_carry_video_fields() {
    let c = Ctx::new().await;
    let channel = c.youtube_channel().await;
    c.ingest(
        &channel,
        &[video("hUYP14z7zOQ", false), video("_ZUqEla8nko", true)],
    )
    .await;
    let entries = c.entries(&channel, false).await;
    let long = by_title(&entries, "Video hUYP14z7zOQ");
    assert_eq!(long["video_id"], "hUYP14z7zOQ");
    // Not looked up yet.
    assert_eq!(long["video_kind"], Value::Null);
    assert_eq!(long["duration_seconds"], Value::Null);
    // A /shorts/ link is a Short before any lookup.
    let short = by_title(&entries, "Video _ZUqEla8nko");
    assert_eq!(short["video_id"], "_ZUqEla8nko");
    assert_eq!(short["video_kind"], "short");

    let id = long["id"].as_i64().unwrap();
    c.t.store
        .set_video_info(id, Some("video"), Some(1386))
        .await
        .unwrap();
    let (_, e) = c
        .call(Method::GET, &format!("/api/v1/entries/{id}"), Value::Null)
        .await;
    assert_eq!(
        (&e["video_kind"], &e["duration_seconds"]),
        (&json!("video"), &json!(1386))
    );

    // Entries that aren't videos have none of it.
    let mut page = video("x", false);
    page.guid = "page".into();
    page.url = "https://example.com/article".into();
    page.title = Some("An article".into());
    c.ingest(&channel, &[page]).await;
    let entries = c.entries(&channel, false).await;
    let article = by_title(&entries, "An article");
    assert_eq!(
        (&article["video_id"], &article["video_kind"]),
        (&Value::Null, &Value::Null)
    );
}

#[tokio::test]
async fn backlog_takes_new_links_once_and_streams_again() {
    let c = Ctx::new().await;
    let channel = c.youtube_channel().await;
    let mut page = video("x", false);
    page.guid = "channel-page".into();
    page.url = "https://www.youtube.com/@MrBeast".into();
    c.ingest(
        &channel,
        &[
            video("aaaaaaaaaaa", false),
            video("bbbbbbbbbbb", true),
            page,
        ],
    )
    .await;
    let since = "2000-01-01T00:00:00.000Z";
    let backlog = c.t.store.video_backlog(since, 3, since, 10).await.unwrap();
    assert_eq!(backlog.len(), 3, "{backlog:?}");
    let id_of = |needle: &str| backlog.iter().find(|b| b.url.contains(needle)).unwrap().id;
    let (a, b, p) = (id_of("aaaa"), id_of("bbbb"), id_of("@MrBeast"));

    c.t.store
        .set_video_info(a, Some("live"), None)
        .await
        .unwrap();
    c.t.store.set_video_info(p, None, None).await.unwrap();
    for _ in 0..3 {
        c.t.store.count_video_attempt(b).await.unwrap();
    }
    // Looked at, or given up on.
    assert!(
        c.t.store
            .video_backlog(since, 3, since, 10)
            .await
            .unwrap()
            .is_empty()
    );
    // A stream is looked at again once its last look is old enough.
    let later = "2999-01-01T00:00:00.000Z";
    let again = c.t.store.video_backlog(since, 3, later, 10).await.unwrap();
    assert_eq!(again.iter().map(|b| b.id).collect::<Vec<_>>(), vec![a]);
    assert_eq!(again[0].video_kind.as_deref(), Some("live"));
    // Only recent entries.
    assert!(
        c.t.store
            .video_backlog(later, 3, later, 10)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn shorts_setting_filters_and_restores() {
    let c = Ctx::new().await;
    let channel = c.youtube_channel().await;
    let uri = format!("/api/v1/channels/{}", channel.id);
    c.ingest(
        &channel,
        &[video("aaaaaaaaaaa", false), video("bbbbbbbbbbb", true)],
    )
    .await;
    // A Short found by the lookup (the feed linked it as a plain video).
    let looked_up = c.entries(&channel, false).await;
    let a = by_title(&looked_up, "Video aaaaaaaaaaa")["id"]
        .as_i64()
        .unwrap();
    assert_eq!(looked_up.len(), 2);
    let (_, body) = c.call(Method::GET, &uri, Value::Null).await;
    // Shorts are kept unless the channel says otherwise.
    assert_eq!(body["config"].get("include_shorts"), None);

    // Off: every Short goes to the Filtered bin.
    let (status, body) = c
        .call(
            Method::PATCH,
            &uri,
            json!({"config": {"include_shorts": false}}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["config"]["include_shorts"], false);
    assert!(
        body["url"]
            .as_str()
            .unwrap()
            .contains("include_shorts=false"),
        "{body}"
    );
    let visible = c.entries(&channel, false).await;
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0]["title"], "Video aaaaaaaaaaa");
    let filtered = c.entries(&channel, true).await;
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0]["filtered_reason"], "short");
    assert_eq!(filtered[0]["status"], "removed");

    // New Shorts are filtered as they arrive.
    c.ingest(
        &channel,
        &[video("ccccccccccc", true), video("ddddddddddd", false)],
    )
    .await;
    let visible = c.entries(&channel, false).await;
    assert_eq!(visible.len(), 2, "{visible:?}");
    assert_eq!(c.entries(&channel, true).await.len(), 2);

    // A Short the lookup found (here: the long one turned out a Short).
    c.t.store
        .set_video_info(a, Some("short"), Some(40))
        .await
        .unwrap();
    let moved =
        c.t.store
            .filter_shorts(channel.id, sluice_store::ShortsScope::Ids(&[a]))
            .await
            .unwrap();
    assert_eq!(moved, 1);

    // A Short taken out of the Filtered bin by hand stays out when the
    // channel is fetched again.
    let rescued = by_title(&c.entries(&channel, true).await, "Video ccccccccccc")["id"]
        .as_i64()
        .unwrap();
    c.t.store
        .set_video_info(rescued, Some("short"), Some(20))
        .await
        .unwrap();
    let (status, _) = c
        .call(
            Method::POST,
            &format!("/api/v1/entries/{rescued}/rescue"),
            Value::Null,
        )
        .await;
    assert!(status.is_success());
    c.ingest(&channel, &[video("ccccccccccc", true)]).await;
    assert_eq!(
        c.t.store.entry(1, rescued).await.unwrap().status(),
        EntryStatus::Unread
    );

    // On again: the Shorts come back, unread.
    let (status, body) = c
        .call(
            Method::PATCH,
            &uri,
            json!({"config": {"include_shorts": true}}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["config"].get("include_shorts"), None);
    assert!(c.entries(&channel, true).await.is_empty());
    let visible = c.entries(&channel, false).await;
    assert_eq!(visible.len(), 4);
    assert!(
        visible.iter().all(|e| e["status"] == "unread"),
        "{visible:?}"
    );
}
