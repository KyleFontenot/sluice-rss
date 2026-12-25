//! Parsing documented payloads, and whole calls against a local fake broker.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use sluice_brokers::anyapi::{self, AnyApi};
use sluice_brokers::brightdata::{self, BrightData};
use sluice_brokers::{Broker, BrokerError, Call, Data, Request, convert};

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/tests/fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

fn ig() -> Request {
    Request::InstagramPosts {
        handle: "nasa".into(),
        cursor: None,
    }
}

#[test]
fn anyapi_instagram_doc_example() {
    let out =
        anyapi::parse_envelope(&ig(), &fixture("anyapi_instagram_user_posts.doc.json")).unwrap();
    assert_eq!(out.cost_usd, Some(0.0003));
    let Data::InstagramPosts { posts, next_cursor } = &out.data else {
        panic!("{out:?}")
    };
    assert_eq!(next_cursor.as_deref(), Some("QVFEX2Z"));
    let fetched = convert::instagram(posts, "nasa");
    assert_eq!(fetched[0].guid, "instagram:3401000000000000000");
    assert_eq!(fetched[0].author_handle.as_deref(), Some("@nasa"));
    assert_eq!(fetched[0].engagement, Some(1_840_000.0));
    assert_eq!(fetched[0].published.unwrap().timestamp(), 1717945200);
    assert!(fetched[0].title.is_none());
}

#[test]
fn anyapi_instagram_carousel_and_reel() {
    let out =
        anyapi::parse_envelope(&ig(), &fixture("anyapi_instagram_user_posts.schema.json")).unwrap();
    let Data::InstagramPosts { posts, .. } = &out.data else {
        panic!()
    };
    let f = convert::instagram(posts, "nasa");
    let carousel = f[0].extra.as_ref().unwrap();
    assert_eq!(carousel["type"], "instagram_post");
    assert_eq!(carousel["media"].as_array().unwrap().len(), 3);
    assert_eq!(carousel["media"][2]["type"], "video");
    assert_eq!(carousel["tagged_users"][0], "esa");
    assert!(
        f[0].content_html
            .as_deref()
            .unwrap()
            .contains("explore/tags/JWST")
    );
    assert_eq!(f[0].author.as_deref(), Some("NASA"));
    let reel = f[1].extra.as_ref().unwrap();
    assert_eq!(reel["is_reel"], true);
    assert_eq!(reel["sound"]["title"], "Original audio");
    // "880000" as a string still counts.
    assert_eq!(f[1].engagement, Some(880_000.0));
}

#[test]
fn anyapi_tiktok() {
    let req = Request::TiktokVideos {
        handle: "nasa".into(),
        cursor: None,
    };
    let doc =
        anyapi::parse_envelope(&req, &fixture("anyapi_tiktok_profile_videos.doc.json")).unwrap();
    let Data::TiktokVideos { videos, .. } = &doc.data else {
        panic!()
    };
    // The marketing example's ISO `createdAt` is read too.
    assert!(videos[0].created_utc.is_some());
    let out =
        anyapi::parse_envelope(&req, &fixture("anyapi_tiktok_profile_videos.schema.json")).unwrap();
    let Data::TiktokVideos { videos, .. } = &out.data else {
        panic!()
    };
    let f = convert::tiktok(videos, "nasa");
    let e = f[0].extra.as_ref().unwrap();
    assert_eq!(e["type"], "tiktok_video");
    assert_eq!(e["pinned"], true);
    assert!(e["video_url"].as_str().unwrap().contains("signature"));
    // Nested author and sound objects are flattened.
    let e2 = f[1].extra.as_ref().unwrap();
    assert_eq!(e2["sound"]["title"], "Clair de Lune");
    assert_eq!(e2["verified"], true);
    assert_eq!(
        f[1].url,
        "https://www.tiktok.com/@nasa/video/7375000000000000002"
    );
}

#[test]
fn anyapi_reddit() {
    let req = Request::SubredditPosts {
        subreddit: "space".into(),
        sort: sluice_brokers::RedditSort::Top,
        timeframe: Some(sluice_channels::RedditTimeframe::Day),
        limit: 250,
    };
    assert_eq!(AnyApi::body(&req)["pages"], 3);
    assert_eq!(AnyApi::body(&req)["limit"], 100);
    let doc =
        anyapi::parse_envelope(&req, &fixture("anyapi_reddit_subreddit_posts.doc.json")).unwrap();
    let Data::RedditPosts { posts, .. } = &doc.data else {
        panic!()
    };
    let f = convert::reddit(posts, None);
    // `t3_` ids keep one prefix, matching posts stored before Reddit was set aside.
    assert_eq!(f[0].guid, "t3_1def567");
    let out = anyapi::parse_envelope(&req, &fixture("anyapi_reddit_subreddit_posts.schema.json"))
        .unwrap();
    let Data::RedditPosts { posts, .. } = &out.data else {
        panic!()
    };
    let f = convert::reddit(posts, None);
    assert_eq!(f.len(), 3, "the NSFW post is dropped");
    let link = f[0].extra.as_ref().unwrap();
    assert_eq!(link["link_url"], "https://www.nasa.gov/news/webb-water");
    assert_eq!(link["domain"], "nasa.gov");
    assert_eq!(f[0].url, "https://www.nasa.gov/news/webb-water");
    let image = f[1].extra.as_ref().unwrap();
    assert!(image["link_url"].is_null());
    assert_eq!(image["media"][0]["url"], "https://i.redd.it/saturn123.jpg");
    assert!(
        f[2].content_html
            .as_deref()
            .unwrap()
            .contains("<strong>$300</strong>")
    );
    assert_eq!(convert::reddit(posts, Some(1000)).len(), 2);
}

#[test]
fn anyapi_misses_and_errors() {
    let out = anyapi::parse_envelope(&ig(), &fixture("anyapi_not_found.doc.json")).unwrap();
    assert_eq!(
        out.data,
        Data::NotFound {
            reason: "not_found".into()
        }
    );
    let e = anyapi::error_for(402, &fixture("anyapi_insufficient_balance.doc.json"));
    assert!(matches!(e, BrokerError::InsufficientFunds { .. }), "{e:?}");
    assert!(e.needs_attention());
    assert!(
        e.to_string().starts_with("anyapi: insufficient balance"),
        "{e}"
    );
    assert!(matches!(
        anyapi::error_for(429, &fixture("anyapi_rate_limited.doc.json")),
        BrokerError::RateLimited { .. }
    ));
    assert!(matches!(
        anyapi::error_for(
            402,
            br#"{"error":"no source under the ceiling","code":"max_cost_exceeded"}"#
        ),
        BrokerError::CostCeiling { .. }
    ));
    assert!(matches!(
        anyapi::error_for(401, b"{}"),
        BrokerError::Unauthorized { .. }
    ));
}

#[test]
fn brightdata_records() {
    let records = brightdata::parse_records(&fixture("brightdata_reddit_posts.doc.json")).unwrap();
    let posts: Vec<_> = records.into_iter().filter_map(|r| r.into_post()).collect();
    assert_eq!(posts[0].score, Some(312));
    assert_eq!(posts[0].flair.as_deref(), Some("Help"));
    let records =
        brightdata::parse_records(&fixture("brightdata_reddit_posts.schema.json")).unwrap();
    assert_eq!(records.len(), 3);
    let posts: Vec<_> = records.into_iter().filter_map(|r| r.into_post()).collect();
    assert_eq!(posts.len(), 2, "the error record is not a post");
    assert_eq!(posts[0].score, Some(4210));
    assert_eq!(posts[0].media.len(), 2);
    assert_eq!(
        posts[1].url.as_deref(),
        Some("https://spacenews.example/starship-recap")
    );
    let f = convert::reddit(&posts, None);
    assert_eq!(f[0].guid, "t3_1w8chn8");
    assert_eq!(
        f[0].comments_url.as_deref(),
        Some("https://www.reddit.com/r/space/comments/1w8chn8/aurora/")
    );
}

// ---- a fake broker -----------------------------------------------------------

/// (sku, body, max_cost_usd) of each call.
type Calls = Arc<Mutex<Vec<(String, String, Option<String>)>>>;

#[derive(Clone, Default)]
struct Seen {
    calls: Calls,
    progress: Arc<Mutex<u32>>,
}

async fn run(
    State(seen): State<Seen>,
    Path(sku): Path<String>,
    Query(q): Query<std::collections::HashMap<String, String>>,
    headers: HeaderMap,
    body: String,
) -> impl IntoResponse {
    let key = headers
        .get("x-api-key")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    seen.calls
        .lock()
        .unwrap()
        .push((sku.clone(), body, q.get("max_cost_usd").cloned()));
    if key != "good-key-123" {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error": "this API key is disabled", "code": "unauthorized"})),
        )
            .into_response();
    }
    let name = match sku.as_str() {
        "instagram.user_posts" => "anyapi_instagram_user_posts.schema.json",
        "instagram.profile" => "anyapi_instagram_profile.doc.json",
        "tiktok.profile_videos" => "anyapi_tiktok_profile_videos.schema.json",
        "reddit.subreddit_posts" => "anyapi_reddit_subreddit_posts.schema.json",
        _ => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": "unknown sku"})),
            )
                .into_response();
        }
    };
    let v: serde_json::Value = serde_json::from_slice(&fixture(name)).unwrap();
    Json(v).into_response()
}

async fn start(seen: Seen) -> String {
    let app = Router::new()
        .route("/v1/run/{sku}", post(run))
        .route(
            "/v1/balance",
            get(|| async { Json(serde_json::json!({"usd": 4.25})) }),
        )
        .route(
            "/datasets/v3/scrape",
            post(|| async {
                (
                    StatusCode::ACCEPTED,
                    Json(serde_json::json!({"snapshot_id": "sd_test1"})),
                )
            }),
        )
        .route(
            "/datasets/v3/progress/{id}",
            get(|State(seen): State<Seen>| async move {
                let mut n = seen.progress.lock().unwrap();
                *n += 1;
                let status = if *n < 2 { "running" } else { "ready" };
                Json(serde_json::json!({"snapshot_id": "sd_test1", "status": status}))
            }),
        )
        .route(
            "/datasets/v3/snapshot/{id}",
            get(|| async {
                let v: serde_json::Value =
                    serde_json::from_slice(&fixture("brightdata_reddit_posts.schema.json"))
                        .unwrap();
                Json(v)
            }),
        )
        .with_state(seen);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

fn guarded() -> reqwest::Client {
    // The SSRF guard, allowing the fake broker on loopback.
    let policy = sluice_net::FetchPolicy::strict()
        .with_allowlist("127.0.0.1")
        .unwrap();
    sluice_channels::client(&policy)
}

#[tokio::test]
async fn anyapi_calls_through_the_guard_with_a_cost_ceiling() {
    let seen = Seen::default();
    let base = start(seen.clone()).await;
    let broker = AnyApi::new(Some(base));
    let http = guarded();
    let call = Call {
        request: ig(),
        max_cost_usd: 0.0032,
    };
    let out = broker.run(&http, "good-key-123", &call).await.unwrap();
    assert_eq!(out.cost_usd, Some(0.0026));
    assert_eq!(out.items, 2);
    let calls = seen.calls.lock().unwrap().clone();
    assert_eq!(calls[0].0, "instagram.user_posts");
    assert_eq!(calls[0].2.as_deref(), Some("0.0032"));
    assert!(calls[0].1.contains("\"handle\":\"nasa\""));
    let err = broker.run(&http, "bad-key-000", &call).await.unwrap_err();
    assert!(matches!(err, BrokerError::Unauthorized { .. }), "{err:?}");
    let account = broker
        .account(&http, "good-key-123")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(account.balance_usd, Some(4.25));
    // The test call is a cheap profile lookup.
    let test = broker.test_request().unwrap();
    let out = broker
        .run(
            &http,
            "good-key-123",
            &Call {
                request: test,
                max_cost_usd: 0.002,
            },
        )
        .await
        .unwrap();
    assert!(
        out.data.summary().contains("@nasa (NASA)"),
        "{}",
        out.data.summary()
    );
}

#[tokio::test]
async fn brightdata_waits_for_the_snapshot() {
    let seen = Seen::default();
    let base = start(seen.clone()).await;
    let broker = BrightData::new(Some(base)).with_poll_wait(Duration::from_millis(10));
    let req = Request::SubredditPosts {
        subreddit: "space".into(),
        sort: sluice_brokers::RedditSort::Top,
        timeframe: Some(sluice_channels::RedditTimeframe::Day),
        limit: 25,
    };
    let body = BrightData::body(&req).unwrap();
    assert_eq!(body["limit_per_input"], 25);
    assert_eq!(body["input"][0]["sort_by"], "Top");
    let out = broker
        .run(
            &guarded(),
            "bd-key-12345",
            &Call {
                request: req,
                max_cost_usd: 0.0,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        out.records, 3,
        "every delivered record counts, errors included"
    );
    assert_eq!(out.items, 2);
    assert_eq!(*seen.progress.lock().unwrap(), 2);
}

#[tokio::test]
async fn the_guard_refuses_private_addresses_without_an_exception() {
    let seen = Seen::default();
    let base = start(seen.clone()).await;
    let strict = sluice_channels::client(&sluice_net::FetchPolicy::strict());
    let err = AnyApi::new(Some(base))
        .run(
            &strict,
            "good-key-123",
            &Call {
                request: ig(),
                max_cost_usd: 0.01,
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, BrokerError::Network { .. }), "{err:?}");
    assert!(seen.calls.lock().unwrap().is_empty());
}
