//! Channels read through a data provider, end to end against a local fake
//! broker: keys, previews, media copies, caps, usage and the Reddit plan.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use sluice_sources::media::{MediaLimits, MediaStore};
use sluice_sources::{Engine, RefreshOutcome, SubscribeError};
use sluice_store::{EntryFilter, Store};

#[derive(Clone)]
struct Fake {
    base: Arc<std::sync::OnceLock<String>>,
    runs: Arc<AtomicUsize>,
    images: Arc<AtomicUsize>,
    scrapes: Arc<AtomicUsize>,
    last_limit: Arc<AtomicUsize>,
}

fn ig_posts(base: &str) -> Value {
    json!({"output": {"found": true, "data": {"nextCursor": null, "posts": [
        {"id": "100", "url": "https://www.instagram.com/p/AAA/", "shortcode": "AAA", "caption": "Pillars #JWST",
         "likes": 5000, "comments": 40, "createdUtc": 1766600000, "username": "nasa", "verified": true,
         "displayName": "NASA", "avatarUrl": format!("{base}/img/avatar.jpg?sig=1"),
         "media": [
            {"type": "photo", "url": format!("{base}/img/p1.jpg?sig=1"), "width": 1080, "height": 1350},
            {"type": "video", "url": format!("{base}/img/p2.jpg?sig=1"), "videoUrl": format!("{base}/vid/big.mp4"), "width": 1080, "height": 1920}
         ]},
        {"id": "101", "url": "https://www.instagram.com/p/BBB/", "caption": "Moon", "likes": 3000, "comments": 10,
         "createdUtc": 1766500000, "username": "nasa", "verified": true, "displayName": "NASA",
         "avatarUrl": format!("{base}/img/avatar.jpg?sig=2"),
         "media": [{"type": "video", "url": format!("{base}/img/p3.jpg"), "videoUrl": format!("{base}/vid/small.mp4")}]}
    ]}}, "provider": "AnyAPI", "costUsd": 0.0026, "items": 2, "replayed": false})
}

async fn run(
    State(f): State<Fake>,
    Path(sku): Path<String>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if headers.get("x-api-key").and_then(|v| v.to_str().ok()) != Some("anyapi-key-123") {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "bad key", "code": "unauthorized"})),
        )
            .into_response();
    }
    f.runs.fetch_add(1, Ordering::SeqCst);
    let base = f.base.get().unwrap().clone();
    match sku.as_str() {
        "instagram.user_posts" => Json(ig_posts(&base)).into_response(),
        "instagram.profile" => Json(json!({"output": {"found": true, "data": {"handle": "nasa", "displayName": "NASA", "followers": 97400000}}, "provider": "AnyAPI", "costUsd": 0.00023, "items": 1})).into_response(),
        _ => (StatusCode::NOT_FOUND, Json(json!({"error": "unknown sku"}))).into_response(),
    }
}

async fn scrape(State(f): State<Fake>, body: String) -> impl IntoResponse {
    f.scrapes.fetch_add(1, Ordering::SeqCst);
    let v: Value = serde_json::from_str(&body).unwrap();
    let n = v["limit_per_input"].as_u64().unwrap() as usize;
    f.last_limit.store(n, Ordering::SeqCst);
    let records: Vec<Value> = (0..n.min(5))
        .map(|i| json!({"post_id": format!("t3_p{i}"), "url": format!("https://www.reddit.com/r/space/comments/p{i}/x/"),
            "user_posted": "astro", "title": format!("Post {i}"), "num_upvotes": 100 + i, "num_comments": 3,
            "date_posted": "2026-12-24T10:00:00Z", "community_name": "space", "photos": [], "videos": []}))
        .collect();
    Json(Value::Array(records))
}

async fn start() -> Fake {
    let fake = Fake {
        base: Arc::default(),
        runs: Arc::default(),
        images: Arc::default(),
        scrapes: Arc::default(),
        last_limit: Arc::default(),
    };
    let app = Router::new()
        .route("/v1/run/{sku}", post(run))
        .route("/datasets/v3/scrape", post(scrape))
        .route(
            "/img/{name}",
            get(|State(f): State<Fake>| async move {
                f.images.fetch_add(1, Ordering::SeqCst);
                (
                    [(header::CONTENT_TYPE, "image/jpeg")],
                    vec![0xFFu8, 0xD8, 0xFF, 0xE0, 1, 2, 3],
                )
            }),
        )
        .route(
            "/vid/small.mp4",
            get(|| async { ([(header::CONTENT_TYPE, "video/mp4")], vec![0u8; 500]) }),
        )
        .route(
            "/vid/big.mp4",
            get(|| async { ([(header::CONTENT_TYPE, "video/mp4")], vec![0u8; 5000]) }),
        )
        .with_state(fake.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    fake.base.set(format!("http://{addr}")).unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    fake
}

async fn setup() -> (Fake, Store, Arc<Engine>, i64, tempdir::Dir) {
    let fake = start().await;
    let store = Store::open_in_memory().await.unwrap();
    let user = store.create_user("kyle", "x", true).await.unwrap();
    let policy = sluice_net::FetchPolicy::strict()
        .with_allowlist("127.0.0.1")
        .unwrap();
    let engine = Engine::new(store.clone(), 30, 2, policy).unwrap();
    let base = fake.base.get().unwrap().clone();
    engine.set_brokers(sluice_brokers::Registry::with_base_urls(
        &[
            ("anyapi".to_owned(), base.clone()),
            ("brightdata".to_owned(), base),
        ]
        .into(),
    ));
    let dir = tempdir::Dir::new();
    engine.set_media(
        MediaStore::new(
            dir.path(),
            MediaLimits {
                max_bytes_per_user: 1024 * 1024,
                max_video_bytes: 1000,
                max_image_bytes: 1000,
            },
        )
        .unwrap(),
    );
    (fake, store, engine, user.id, dir)
}

mod tempdir {
    pub struct Dir(std::path::PathBuf);
    impl Dir {
        pub fn new() -> Self {
            let p = std::env::temp_dir().join(format!(
                "sluice-brokers-{}",
                sluice_sources::media::new_token()
            ));
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
        pub fn path(&self) -> &std::path::Path {
            &self.0
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

#[tokio::test]
async fn instagram_through_anyapi_with_media_copies_and_a_spend_cap() {
    let (fake, store, engine, uid, dir) = setup().await;

    // No provider: a clear refusal, nothing called.
    let err = engine
        .subscribe_input(uid, "ig:nasa", &[], None, None)
        .await
        .unwrap_err();
    let SubscribeError::Channel(e) = err else {
        panic!("{err:?}")
    };
    assert!(e.to_string().contains("Data providers"), "{e}");
    assert_eq!(fake.runs.load(Ordering::SeqCst), 0);

    store
        .set_integration(uid, "anyapi_api_key", Some("anyapi-key-123"))
        .await
        .unwrap();
    let channel = engine
        .subscribe_input(uid, "https://www.instagram.com/nasa/", &[], None, None)
        .await
        .unwrap();
    assert_eq!(channel.channel_type, "instagram");
    assert_eq!(fake.runs.load(Ordering::SeqCst), 1, "one paid call");
    let (_, entries) = store.entries(uid, &EntryFilter::default()).await.unwrap();
    assert_eq!(entries.len(), 2);
    let first = entries.iter().find(|e| e.guid == "instagram:100").unwrap();
    assert!(first.title.is_empty(), "social posts have no title");
    assert!(
        first
            .author_avatar
            .as_deref()
            .unwrap()
            .starts_with("/api/v1/media/"),
        "{:?}",
        first.author_avatar
    );
    let extras = store.extras_of(&[first.id]).await.unwrap();
    let extra: Value = serde_json::from_str(&extras[&first.id]).unwrap();
    assert!(
        extra["media"][0]["url"]
            .as_str()
            .unwrap()
            .starts_with("/api/v1/media/"),
        "{extra}"
    );
    // The big video stays at the provider, with its expiry.
    assert!(
        extra["media"][1]["video_url"]
            .as_str()
            .unwrap()
            .ends_with("/vid/big.mp4")
    );
    assert_eq!(extra["media"][1]["video_remote"], true);
    let second = entries.iter().find(|e| e.guid == "instagram:101").unwrap();
    let extras = store.extras_of(&[second.id]).await.unwrap();
    let extra2: Value = serde_json::from_str(&extras[&second.id]).unwrap();
    assert!(
        extra2["media"][0]["video_url"]
            .as_str()
            .unwrap()
            .starts_with("/api/v1/media/"),
        "small video kept"
    );
    // One copy of the account's avatar, shared, still on disk.
    assert_eq!(first.author_avatar, second.author_avatar);
    let avatar = first
        .author_avatar
        .as_deref()
        .unwrap()
        .rsplit('/')
        .next()
        .unwrap();
    assert!(engine.media().unwrap().path(avatar).unwrap().exists());
    // The copy is on disk.
    let token = extra["media"][0]["url"]
        .as_str()
        .unwrap()
        .rsplit('/')
        .next()
        .unwrap()
        .to_owned();
    let row = store.media_by_token(&token).await.unwrap().unwrap();
    assert_eq!(row.mime_type, "image/jpeg");
    assert!(engine.media().unwrap().path(&token).unwrap().exists());
    assert!(dir.path().exists());

    // A second poll reuses every copy.
    let images = fake.images.load(Ordering::SeqCst);
    let channel = store.channel(uid, channel.id).await.unwrap();
    assert!(matches!(
        engine.refresh(&channel).await,
        RefreshOutcome::Updated { .. }
    ));
    assert_eq!(
        fake.images.load(Ordering::SeqCst),
        images,
        "no new downloads"
    );
    // The next poll is 6 hours out.
    let channel = store.channel(uid, channel.id).await.unwrap();
    let next =
        chrono::DateTime::parse_from_rfc3339(channel.next_check_at.as_deref().unwrap()).unwrap();
    assert!(next.timestamp() - chrono::Utc::now().timestamp() > 5 * 3600);

    // Usage: two calls, reported costs.
    let usage = store
        .broker_usage_since(uid, &sluice_store::month_start())
        .await
        .unwrap();
    assert_eq!(usage[0].calls, 2);
    assert!((usage[0].cost_usd - 0.0052).abs() < 1e-9);
    let calls = store.broker_calls(uid, 10).await.unwrap();
    assert_eq!(calls[0].purpose, "poll");
    assert_eq!(calls[1].purpose, "preview");

    // A cap below what the next call may cost stops polling until the 1st.
    store
        .set_integration(uid, "broker_spend_cap_usd", Some("0.006"))
        .await
        .unwrap();
    let RefreshOutcome::Failed(message) = engine.refresh(&channel).await else {
        panic!()
    };
    assert!(
        message.starts_with("Monthly data-provider spend cap reached"),
        "{message}"
    );
    assert_eq!(fake.runs.load(Ordering::SeqCst), 2, "no call past the cap");
    let channel = store.channel(uid, channel.id).await.unwrap();
    assert!(
        channel
            .next_check_at
            .as_deref()
            .unwrap()
            .ends_with("-01T00:00:05.000Z")
    );
}

#[tokio::test]
async fn reddit_through_the_free_tier_with_a_record_cap_and_reactivation() {
    let (fake, store, engine, uid, _dir) = setup().await;
    // A channel from before Reddit was set aside.
    let old = store
        .create_typed_channel(
            uid,
            "https://www.reddit.com/r/space/#reddit:x",
            Some("r/space"),
            Some("https://www.reddit.com/r/space/"),
            "reddit",
            Some(r#"{"target":{"type":"subreddit","name":"space"},"sort":"top"}"#),
        )
        .await
        .unwrap();
    assert!(old.is_retired());
    assert!(
        store
            .due_channels(10)
            .await
            .unwrap()
            .iter()
            .all(|c| c.id != old.id)
    );
    assert!(
        engine.reactivate_reddit(uid, old.id).await.is_err(),
        "needs a provider first"
    );

    store
        .set_integration(uid, "brightdata_api_key", Some("bd-key-123456"))
        .await
        .unwrap();
    let back = engine.reactivate_reddit(uid, old.id).await.unwrap();
    assert!(!back.is_retired());
    assert!(
        store
            .due_channels(10)
            .await
            .unwrap()
            .iter()
            .any(|c| c.id == old.id)
    );
    assert!(matches!(
        engine.refresh(&back).await,
        RefreshOutcome::Updated { inserted: 5, .. }
    ));
    assert_eq!(fake.scrapes.load(Ordering::SeqCst), 1);

    // A new subreddit, planned within the free tier.
    let chosen = engine
        .choose_broker(uid, sluice_brokers::Platform::Reddit, "auto")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(chosen.broker.id(), "brightdata");
    let plan = engine.reddit_plan(uid, &chosen, None).await.unwrap();
    assert_eq!(plan.channels.len(), 1);
    assert!(plan.fits, "{}", plan.summary);

    // A cap of 400 a month: the week's top 25 daily is ≈761; the plan
    // polls it every 3 days instead.
    store
        .set_integration(uid, "brightdata_record_cap", Some("400"))
        .await
        .unwrap();
    let plan = engine.reddit_plan(uid, &chosen, None).await.unwrap();
    assert!(!plan.fits);
    assert_eq!(plan.channels[0].limit, 25, "{plan:?}");
    assert_eq!(plan.channels[0].interval_hours, 72);
    let back = store.channel(uid, old.id).await.unwrap();
    assert!(matches!(
        engine.refresh(&back).await,
        RefreshOutcome::Updated { .. }
    ));
    assert_eq!(fake.last_limit.load(Ordering::SeqCst), 25);
    let back = store.channel(uid, old.id).await.unwrap();
    let next =
        chrono::DateTime::parse_from_rfc3339(back.next_check_at.as_deref().unwrap()).unwrap();
    assert!(
        next.timestamp() - chrono::Utc::now().timestamp() > 71 * 3600,
        "planned interval"
    );

    // A cap of 8 can't hold even the smallest poll: paused, nothing called.
    store
        .set_integration(uid, "brightdata_record_cap", Some("8"))
        .await
        .unwrap();
    let back = store.channel(uid, old.id).await.unwrap();
    let RefreshOutcome::Failed(message) = engine.refresh(&back).await else {
        panic!()
    };
    assert!(
        message.starts_with("Paused by the Reddit budget plan"),
        "{message}"
    );
    assert_eq!(fake.scrapes.load(Ordering::SeqCst), 2);
    let usage = store
        .broker_usage_since(uid, &sluice_store::month_start())
        .await
        .unwrap();
    assert_eq!(usage[0].records, 10, "5 + 5 delivered records counted");
}
