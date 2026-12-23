//! Digest mode, briefings, catch-ups and the migration of old digests,
//! against a fake OpenAI-compatible endpoint.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::{Method, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};

use crate::tests::TestApp;

/// Five posts: four long enough to need a summary (each with a version,
/// a price and a date to keep), one short.
fn rss() -> String {
    let mut items = String::new();
    for i in 1..=5 {
        let body = if i == 3 {
            "Short note: patch 3.3 is out.".to_owned()
        } else {
            format!(
                "Acme released version 3.{i} on March {i}, priced at ${i}9 per seat. {}",
                "The release notes list many small fixes across the tool chain. ".repeat(12)
            )
        };
        items.push_str(&format!(
            "<item><title>Release {i}</title><link>https://news.example/{i}</link><guid>n-{i}</guid>\
             <description>{body}</description></item>"
        ));
    }
    format!(
        r#"<?xml version="1.0"?><rss version="2.0"><channel><title>Acme News</title>
<link>https://news.example/</link>{items}</channel></rss>"#
    )
}

type Prompts = Arc<Mutex<Vec<(String, String)>>>;

struct Fake {
    base: String,
    prompts: Prompts,
    fail: Arc<AtomicBool>,
}

/// Serves the feed at `/feed.xml` and a chat completions endpoint that
/// answers the digest prompts: per-post summaries echoing the post's first
/// sentence, topics that leave posts out (to check none is dropped), a
/// short overview. With `fail` set, every call is a 503.
async fn fake() -> Fake {
    let prompts: Prompts = Arc::default();
    let fail = Arc::new(AtomicBool::new(false));
    let (p, f) = (prompts.clone(), fail.clone());
    let feed = rss();
    let app = Router::new()
        .route(
            "/feed.xml",
            get(move || {
                let feed = feed.clone();
                async move { ([(header::CONTENT_TYPE, "application/rss+xml")], feed) }
            }),
        )
        .route(
            "/v1/chat/completions",
            post(move |Json(body): Json<Value>| {
                let (prompts, fail) = (p.clone(), f.clone());
                async move {
                    if fail.load(Ordering::SeqCst) {
                        return (StatusCode::SERVICE_UNAVAILABLE, "model loading").into_response();
                    }
                    let system = body["messages"][0]["content"]
                        .as_str()
                        .unwrap_or("")
                        .to_owned();
                    let user = body["messages"][1]["content"]
                        .as_str()
                        .unwrap_or("")
                        .to_owned();
                    prompts.lock().unwrap().push((system.clone(), user.clone()));
                    let reply = if system.starts_with("You summarise posts") {
                        let mut list = Vec::new();
                        for block in user.split("\n\n") {
                            let Some((n, rest)) = block.trim().split_once(". Title: ") else {
                                continue;
                            };
                            let first = rest
                                .lines()
                                .nth(2)
                                .unwrap_or("")
                                .split(". ")
                                .next()
                                .unwrap_or("");
                            list.push(json!({"n": n.trim().parse::<i64>().unwrap_or(0),
                                             "summary": format!("{first}.")}));
                        }
                        json!({ "summaries": list }).to_string()
                    } else if system.starts_with("You organise a digest") {
                        json!({"overview": "Acme shipped several releases.",
                               "topics": [{"title": "Releases", "posts": [1, 2]}]})
                        .to_string()
                    } else {
                        "Acme shipped several releases.".to_owned()
                    };
                    Json(json!({"choices": [{"finish_reason": "stop", "message": {"content": reply}}],
                                "usage": {"prompt_tokens": 100, "completion_tokens": 30}}))
                    .into_response()
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Fake {
        base: format!("http://{addr}"),
        prompts,
        fail,
    }
}

struct Setup {
    t: TestApp,
    fake: Fake,
    bearer: String,
    feed_id: i64,
    channel_id: i64,
}

impl Setup {
    async fn new(with_ai: bool) -> Self {
        let fake = fake().await;
        let t = TestApp::new().await;
        let bearer = format!("Bearer {}", t.token().await);
        let mut s = Self {
            t,
            fake,
            bearer,
            feed_id: 0,
            channel_id: 0,
        };
        let (_, feed) = s
            .call(Method::POST, "/api/v1/feeds", json!({"title": "Main"}))
            .await;
        s.feed_id = feed["id"].as_i64().unwrap();
        let url = format!("{}/feed.xml", s.fake.base);
        let (status, channel) = s
            .call(
                Method::POST,
                "/api/v1/channels",
                json!({"url": url, "feed_ids": [s.feed_id]}),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{channel}");
        s.channel_id = channel["id"].as_i64().unwrap();
        if with_ai {
            s.ai_on().await;
        }
        s
    }

    async fn ai_on(&self) {
        let (status, body) = self
            .call(
                Method::PUT,
                "/api/v1/ai/settings",
                json!({"base_url": format!("{}/v1", self.fake.base), "triage_model": "m"}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    async fn call(&self, method: Method, uri: &str, body: Value) -> (StatusCode, Value) {
        let auth = [("authorization", self.bearer.as_str())];
        self.t.json(method, uri, &auth, body).await
    }

    async fn get(&self, uri: &str) -> Value {
        let (status, body) = self.call(Method::GET, uri, Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{uri}: {body}");
        body
    }

    async fn channel(&self, id: i64) -> Value {
        self.get(&format!("/api/v1/channels/{id}")).await
    }

    async fn stream(&self) -> Vec<Value> {
        self.get(&format!("/api/v1/feeds/{}/stream", self.feed_id))
            .await["entries"]
            .as_array()
            .unwrap()
            .clone()
    }

    /// Starts a run and waits until it is recorded.
    async fn run(&self, id: i64) -> Value {
        let before = self.channel(id).await["digest"]["last_run_at"].clone();
        let (status, body) = self
            .call(
                Method::POST,
                &format!("/api/v1/channels/{id}/digest/run"),
                Value::Null,
            )
            .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        for _ in 0..400 {
            let c = self.channel(id).await;
            if c["digest"]["running"] == false && c["digest"]["last_run_at"] != before {
                return c;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("digest never finished");
    }
}

#[tokio::test]
async fn digest_mode_groups_posts_into_digests() {
    let s = Setup::new(false).await;
    let cid = s.channel_id;
    assert_eq!(s.channel(cid).await["digest"], Value::Null);
    assert_eq!(s.stream().await.len(), 5);

    // Without AI, digest mode still turns on, in fallback: posts stay visible.
    let (status, c) = s
        .call(
            Method::PATCH,
            &format!("/api/v1/channels/{cid}"),
            json!({"digest": {"schedule": {"type": "every_posts", "count": 3}}}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{c}");
    assert_eq!(c["digest"]["enabled"], true);
    assert_eq!(c["digest"]["fallback"], true);
    assert!(
        c["digest"]["last_error"]
            .as_str()
            .unwrap()
            .contains("no AI endpoint")
    );
    assert_eq!(c["digest"]["max_posts_per_digest"], 40);
    assert_eq!(c["digest"]["next_run_at"], Value::Null);
    assert_eq!(s.stream().await.len(), 5);
    let (status, _) = s
        .call(
            Method::POST,
            &format!("/api/v1/channels/{cid}/digest/run"),
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);

    for bad in [
        json!({"schedule": {"type": "every_posts", "count": 1}}),
        json!({"schedule": {"type": "daily", "hour": 24}}),
        json!({"max_posts_per_digest": 500}),
        json!({"schedule": {"type": "weekly"}}),
    ] {
        let (status, body) = s
            .call(
                Method::PATCH,
                &format!("/api/v1/channels/{cid}"),
                json!({ "digest": bad }),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }

    // With AI: the waiting posts leave the stream until the digest is made.
    s.ai_on().await;
    let (_, c) = s
        .call(
            Method::PATCH,
            &format!("/api/v1/channels/{cid}"),
            json!({"digest": {"enabled": true}}),
        )
        .await;
    assert_eq!(c["digest"]["fallback"], false, "{c}");
    assert_eq!(c["digest"]["pending"], 5);
    assert!(s.stream().await.is_empty());

    let c = s.run(cid).await;
    assert_eq!(c["digest"]["last_error"], Value::Null, "{c}");
    assert_eq!(c["digest"]["pending"], 0);
    let digest_id = c["digest"]["last_entry_id"].as_i64().unwrap();

    // The stream holds the digest only: one post of the channel.
    let stream = s.stream().await;
    assert_eq!(stream.len(), 1);
    let d = &stream[0];
    assert_eq!(d["id"], digest_id);
    assert_eq!(d["channel_id"], cid);
    let title = d["title"].as_str().unwrap();
    assert!(title.starts_with("Acme News — "), "{title}");
    assert!(title.ends_with("digest (5 posts)"), "{title}");
    let meta = &d["digest"];
    assert_eq!(meta["kind"], "channel");
    assert_eq!(meta["model"], "m");
    assert_eq!(meta["covered_ids"].as_array().unwrap().len(), 5);
    assert_eq!(meta["overview"], "Acme shipped several releases.");
    // Every post is in exactly one section; the ones the model left out
    // are under "Other posts" with their own summaries.
    let sections = meta["sections"].as_array().unwrap();
    let titles: Vec<&str> = sections
        .iter()
        .map(|x| x["title"].as_str().unwrap())
        .collect();
    assert_eq!(titles, ["Releases", "Other posts"]);
    let mut ids: Vec<i64> = sections
        .iter()
        .flat_map(|x| {
            x["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|i| i["entry_id"].as_i64().unwrap())
        })
        .collect();
    ids.sort_unstable();
    let mut covered: Vec<i64> = meta["covered_ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_i64().unwrap())
        .collect();
    covered.sort_unstable();
    assert_eq!(ids, covered);
    let html = d["content"].as_str().unwrap();
    for i in 1..=5 {
        assert!(
            html.contains(&format!("https://news.example/{i}")),
            "{html}"
        );
    }
    // Details survive: versions, dates and prices from the posts.
    assert!(
        html.contains("version 3.4 on March 4, priced at $49 per seat"),
        "{html}"
    );
    assert!(html.contains("Short note: patch 3.3 is out."));
    assert!(html.contains("<h3>Covered posts</h3>"));
    assert!(meta["calls"].as_i64().unwrap() >= 2);
    // Four long posts fit one map call; the short one needed none.
    let map_calls = s
        .fake
        .prompts
        .lock()
        .unwrap()
        .iter()
        .filter(|(sys, _)| sys.starts_with("You summarise posts"))
        .count();
    assert_eq!(map_calls, 1);

    // Covered posts point at the digest and don't count as unread.
    let posts = s
        .get(&format!("/api/v1/entries?channel_id={cid}&limit=50"))
        .await;
    let posts = posts["entries"].as_array().unwrap();
    assert_eq!(posts.len(), 6);
    for p in posts.iter().filter(|p| p["id"] != digest_id) {
        assert_eq!(p["in_digest"], digest_id, "{p}");
        // Long posts keep the summary the map step wrote; a short post is
        // its own summary.
        assert_eq!(p["summary"].is_string(), p["title"] != "Release 3", "{p}");
    }
    assert_eq!(s.channel(cid).await["unread_count"], 1);
    let feeds = s.get("/api/v1/feeds").await;
    let main = feeds["feeds"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["id"] == s.feed_id)
        .unwrap()
        .clone();
    assert_eq!(main["unread_count"], 1, "{main}");

    // Reading the digest reads what it covers.
    let (_, changed) = s
        .call(
            Method::POST,
            "/api/v1/entries/state",
            json!({"ids": [digest_id], "status": "read"}),
        )
        .await;
    assert_eq!(changed["changed"], 1);
    let unread = s
        .get(&format!("/api/v1/entries?channel_id={cid}&status=unread"))
        .await;
    assert_eq!(unread["total"], 0);

    // Sync sends covered posts again (in_digest changed).
    let sync = s.get("/api/v1/sync?since=0&limit=5000").await;
    assert!(
        sync["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["in_digest"] == digest_id)
    );

    // Turning it off shows every post again.
    let (_, c) = s
        .call(
            Method::PATCH,
            &format!("/api/v1/channels/{cid}"),
            json!({"digest": null}),
        )
        .await;
    assert_eq!(c["digest"]["enabled"], false);
    assert_eq!(s.stream().await.len(), 6);
}

#[tokio::test]
async fn failed_digests_fall_back_to_posts() {
    let s = Setup::new(true).await;
    let cid = s.channel_id;
    let (_, c) = s
        .call(
            Method::PATCH,
            &format!("/api/v1/channels/{cid}"),
            json!({"digest": {"schedule": {"type": "every_hours", "hours": 6}, "max_posts_per_digest": 5}}),
        )
        .await;
    assert!(c["digest"]["next_run_at"].is_string(), "{c}");
    assert!(s.stream().await.is_empty());

    s.fake.fail.store(true, Ordering::SeqCst);
    let c = s.run(cid).await;
    assert_eq!(c["digest"]["fallback"], true, "{c}");
    assert!(c["digest"]["last_error"].as_str().unwrap().contains("503"));
    // Nothing is lost: the waiting posts are shown one by one.
    assert_eq!(s.stream().await.len(), 5);
    // The retry is within the hour.
    let next = sluice_core::time::parse(c["digest"]["next_run_at"].as_str().unwrap()).unwrap();
    assert!(next <= sluice_core::time::now() + chrono::Duration::minutes(61));

    s.fake.fail.store(false, Ordering::SeqCst);
    let c = s.run(cid).await;
    assert_eq!(c["digest"]["fallback"], false, "{c}");
    let stream = s.stream().await;
    assert_eq!(stream.len(), 1);
    assert_eq!(
        stream[0]["digest"]["covered_ids"].as_array().unwrap().len(),
        5
    );
}

async fn catchup_header(s: &Setup, uri: &str) -> (StatusCode, String) {
    use tower::ServiceExt;
    let req = axum::http::Request::builder()
        .method(Method::GET)
        .uri(uri)
        .header("authorization", &s.bearer)
        .body(axum::body::Body::empty())
        .unwrap();
    let res = s.t.app.clone().oneshot(req).await.unwrap();
    assert_eq!(
        res.headers()["access-control-expose-headers"],
        "Sluice-Catchup"
    );
    (
        res.status(),
        res.headers()["sluice-catchup"].to_str().unwrap().to_owned(),
    )
}

#[tokio::test]
async fn briefings_and_catchups() {
    let s = Setup::new(true).await;
    let feed = s.feed_id;
    // A briefing for the Feed, in the Feed with a high weight.
    let (status, b) = s
        .call(
            Method::POST,
            "/api/v1/channels",
            json!({"spec": {"kind": "briefing", "config": {"feed_id": feed, "hour": 7, "utc_offset_minutes": -360}},
                   "feed_ids": [feed], "weight": 3}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{b}");
    assert_eq!(b["kind"], "digest");
    assert_eq!(b["channel_type"], "briefing");
    assert_eq!(b["title"], "Morning briefing: Main");
    assert_eq!(b["url"], format!("sluice:briefing/feed/{feed}"));
    assert_eq!(b["config"]["max_posts"], 60);
    assert_eq!(b["digest"]["schedule"]["type"], "daily");
    assert!(
        b["digest"]["next_run_at"]
            .as_str()
            .unwrap()
            .ends_with("T13:00:00.000Z")
    );
    let bid = b["id"].as_i64().unwrap();
    let (status, _) = s
        .call(
            Method::POST,
            "/api/v1/channels",
            json!({"spec": {"kind": "briefing", "config": {"feed_id": feed}}}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = s
        .call(
            Method::POST,
            "/api/v1/channels",
            json!({"spec": {"kind": "briefing", "config": {"hour": 30}}}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, b2) = s
        .call(
            Method::PATCH,
            &format!("/api/v1/channels/{bid}"),
            json!({"config": {"hour": 8}}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{b2}");
    assert_eq!(b2["config"]["hour"], 8);
    assert!(
        b2["digest"]["next_run_at"]
            .as_str()
            .unwrap()
            .ends_with("T14:00:00.000Z")
    );
    let (status, _) = s
        .call(
            Method::PATCH,
            &format!("/api/v1/channels/{bid}"),
            json!({"digest": {"enabled": true}}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let c = s.run(bid).await;
    assert_eq!(c["digest"]["last_error"], Value::Null, "{c}");
    let entry = s
        .get(&format!("/api/v1/entries/{}", c["digest"]["last_entry_id"]))
        .await;
    let meta = &entry["digest"];
    assert_eq!(meta["kind"], "briefing");
    assert_eq!(meta["feed_id"], feed);
    assert_eq!(meta["covered_ids"].as_array().unwrap().len(), 5);
    assert_eq!(meta["sections"][0]["title"], "Top stories");
    assert_eq!(meta["sections"][0]["items"][0]["rank"], 1);
    assert!(entry["title"].as_str().unwrap().contains("(5 posts)"));
    // A briefing is a post of its channel: in the Feed next to the posts it
    // covers, which stay.
    let stream = s.stream().await;
    assert_eq!(stream.len(), 6);
    assert!(stream.iter().any(|e| e["digest"]["kind"] == "briefing"));

    // What I missed.
    let uri = format!("/api/v1/feeds/{feed}/catchup");
    assert_eq!(
        catchup_header(&s, &uri).await,
        (StatusCode::NO_CONTENT, "not-configured".into())
    );
    let (status, _) = s.call(Method::POST, &uri, Value::Null).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, cu) = s
        .call(
            Method::POST,
            "/api/v1/channels",
            json!({"spec": {"config": {"kind": "catchup", "config": {"away_hours": 1, "min_unread": 5}}}}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{cu}");
    assert_eq!(cu["title"], "What I missed");
    let (status, _) = s
        .call(
            Method::POST,
            "/api/v1/channels",
            json!({"spec": {"kind": "catchup"}}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    // Posts arrived just now: not away.
    assert_eq!(catchup_header(&s, &uri).await.1, "not-needed");
    let (status, started) = s.call(Method::POST, &uri, Value::Null).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{started}");
    let mut ready = Value::Null;
    for _ in 0..400 {
        let (status, body) = s.call(Method::GET, &uri, Value::Null).await;
        if status == StatusCode::OK {
            ready = body;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(ready["digest"]["kind"], "catchup", "{ready}");
    assert_eq!(ready["digest"]["feed_id"], feed);
    assert!(
        ready["title"]
            .as_str()
            .unwrap()
            .starts_with("What I missed in Main — 5 posts")
    );
    let id = ready["id"].as_i64().unwrap();
    let (_, changed) = s
        .call(
            Method::POST,
            &format!("/api/v1/entries/{id}/mark-covered-read"),
            Value::Null,
        )
        .await;
    assert_eq!(changed["changed"], 5);
    s.call(
        Method::POST,
        "/api/v1/entries/state",
        json!({"ids": [id], "status": "read"}),
    )
    .await;
    assert_eq!(catchup_header(&s, &uri).await.1, "not-needed");
}

#[tokio::test]
async fn old_digests_are_migrated() {
    let s = Setup::new(false).await;
    let store = &s.t.store;
    let hn = store
        .create_channel(1, "https://hnrss.org/frontpage", Some("HN"), None)
        .await
        .unwrap();
    let input = |scope: &str, extra: Value| -> sluice_store::DigestInput {
        let mut v = json!({"name": format!("{scope} digest"), "scope": scope, "hour": 6,
                           "utc_offset_minutes": 60, "max_items": 30});
        for (k, x) in extra.as_object().unwrap() {
            v[k] = x.clone();
        }
        serde_json::from_value(v).unwrap()
    };
    let chan = store
        .create_digest(
            1,
            input(
                "channel",
                json!({"channel_id": s.channel_id, "every_days": 2}),
            ),
        )
        .await
        .unwrap();
    let hnd = store
        .create_digest(1, input("hackernews", json!({})))
        .await
        .unwrap();
    let all = store
        .create_digest(1, input("all", json!({})))
        .await
        .unwrap();
    let feed = store
        .create_digest(
            1,
            input("feed", json!({"feed_id": s.feed_id, "enabled": false})),
        )
        .await
        .unwrap();
    // A digest written by the old jobs stays readable where it was.
    let old = store
        .add_digest_entry(
            1,
            &sluice_store::NewDigestEntry {
                title: "Old digest".into(),
                content: "<p>old</p>".into(),
                url: String::new(),
            },
        )
        .await
        .unwrap();

    assert_eq!(store.migrate_legacy_digests().await.unwrap(), 4);
    assert_eq!(store.migrate_legacy_digests().await.unwrap(), 0);

    let c = s.channel(s.channel_id).await;
    assert_eq!(c["digest"]["enabled"], true);
    assert_eq!(
        c["digest"]["schedule"],
        json!({"type": "every_hours", "hours": 48, "utc_offset_minutes": 60})
    );
    assert_eq!(c["digest"]["max_posts_per_digest"], 30);
    let h = s.channel(hn.id).await;
    assert_eq!(
        h["digest"]["schedule"],
        json!({"type": "daily", "hour": 6, "utc_offset_minutes": 60})
    );
    let list = s.get("/api/v1/digests").await;
    let list = list["digests"].as_array().unwrap().clone();
    let by_id = |id: i64| list.iter().find(|d| d["id"] == id).unwrap().clone();
    assert_eq!(
        by_id(chan.id)["migrated_to"],
        json!({"type": "channel_digest", "channel_id": s.channel_id})
    );
    assert_eq!(by_id(hnd.id)["migrated_to"]["channel_id"], hn.id);
    let all_to = by_id(all.id)["migrated_to"].clone();
    assert_eq!(all_to["type"], "briefing");
    assert_eq!(by_id(all.id)["deprecated"], true);
    let b = s.channel(all_to["channel_id"].as_i64().unwrap()).await;
    assert_eq!(b["title"], "all digest");
    assert_eq!(b["url"], "sluice:briefing/all");
    assert_eq!(b["config"]["hour"], 6);
    let feed_to = by_id(feed.id);
    assert_eq!(feed_to["enabled"], false);
    let fb = s
        .channel(feed_to["migrated_to"]["channel_id"].as_i64().unwrap())
        .await;
    assert_eq!(fb["url"], format!("sluice:briefing/feed/{}", s.feed_id));
    assert_eq!(fb["digest"]["enabled"], false);

    let entry = s.get(&format!("/api/v1/entries/{}", old.id)).await;
    assert_eq!(entry["title"], "Old digest");

    // PATCH and DELETE act on what a job became.
    let (status, d) = s
        .call(
            Method::PATCH,
            &format!("/api/v1/digests/{}", chan.id),
            json!({"hour": 9, "every_days": 1}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{d}");
    assert_eq!(
        s.channel(s.channel_id).await["digest"]["schedule"],
        json!({"type": "daily", "hour": 9, "utc_offset_minutes": 60})
    );
    let (status, _) = s
        .call(
            Method::DELETE,
            &format!("/api/v1/digests/{}", chan.id),
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(s.channel(s.channel_id).await["digest"]["enabled"], false);
}
