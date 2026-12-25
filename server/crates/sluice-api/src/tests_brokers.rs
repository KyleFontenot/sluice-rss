//! Data providers through the API: keys never returned, lookups that say
//! when a provider is needed, Test key, previews, media copies, usage, the
//! Reddit plan and re-activating a Reddit channel set aside.

use axum::Router;
use axum::body::Body;
use axum::extract::Path;
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use serde_json::{Value, json};

use crate::tests::TestApp;

async fn fake_broker() -> String {
    let base = std::sync::Arc::new(std::sync::OnceLock::<String>::new());
    let b = base.clone();
    let app = Router::new()
        .route(
            "/v1/run/{sku}",
            post(move |Path(sku): Path<String>, headers: HeaderMap| {
                let base = b.get().cloned().unwrap();
                async move {
                    if headers.get("x-api-key").and_then(|v| v.to_str().ok()) != Some("anyapi-key-123") {
                        return (StatusCode::UNAUTHORIZED, axum::Json(json!({"error": "this API key is disabled"}))).into_response();
                    }
                    let body = match sku.as_str() {
                        "instagram.profile" => json!({"output": {"found": true, "data": {"handle": "nasa", "displayName": "NASA", "followers": 97400000, "verified": true}}, "provider": "AnyAPI", "costUsd": 0.00023, "items": 1}),
                        "instagram.user_posts" => json!({"output": {"found": true, "data": {"posts": [
                            {"id": "1", "url": "https://www.instagram.com/p/X/", "caption": "Hello #space", "likes": 10, "comments": 1, "createdUtc": 1766600000, "username": "nasa", "verified": true, "displayName": "NASA",
                             "avatarUrl": format!("{base}/img/a.jpg"), "media": [{"type": "photo", "url": format!("{base}/img/p.jpg"), "width": 1080, "height": 1080}]}
                        ]}}, "provider": "AnyAPI", "costUsd": 0.0026, "items": 1}),
                        "reddit.subreddit_posts" => json!({"output": {"found": true, "data": {"posts": [
                            {"id": "t3_a1", "title": "A post", "author": "x", "score": 10, "numComments": 2, "url": "https://example.com/story", "permalink": "/r/space/comments/a1/a_post/", "createdUtc": 1766600000, "subreddit": "space"}
                        ]}}, "provider": "AnyAPI", "costUsd": 0.0003, "items": 1}),
                        _ => return (StatusCode::NOT_FOUND, axum::Json(json!({"error": "unknown sku"}))).into_response(),
                    };
                    axum::Json(body).into_response()
                }
            }),
        )
        .route("/v1/balance", get(|| async { axum::Json(json!({"usd": 9.5})) }))
        .route(
            "/img/{name}",
            get(|| async { ([(header::CONTENT_TYPE, "image/jpeg")], vec![0xFFu8, 0xD8, 0xFF, 0xE0, 9, 9, 9, 9]) }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    base.set(url.clone()).unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

async fn app_with_broker() -> (TestApp, std::path::PathBuf) {
    let t = TestApp::new().await;
    let base = fake_broker().await;
    t.engine
        .set_brokers(sluice_brokers::Registry::with_base_urls(
            &[("anyapi".to_owned(), base)].into(),
        ));
    let dir = std::env::temp_dir().join(format!(
        "sluice-api-media-{}",
        sluice_sources::media::new_token()
    ));
    t.engine.set_media(
        sluice_sources::media::MediaStore::new(&dir, sluice_sources::media::MediaLimits::default())
            .unwrap(),
    );
    (t, dir)
}

#[tokio::test]
async fn providers_keys_lookup_preview_media_and_usage() {
    let (t, dir) = app_with_broker().await;
    let bearer = format!("Bearer {}", t.token().await);
    let auth = [("authorization", bearer.as_str())];

    let (status, b) = t
        .json(Method::GET, "/api/v1/brokers", &auth, Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK, "{b}");
    assert!(b["notice"].as_str().unwrap().contains("own key"));
    assert_eq!(b["spend_cap_usd"], 2.0);
    let anyapi = b["brokers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["id"] == "anyapi")
        .unwrap();
    assert_eq!(anyapi["key_set"], false);
    assert_eq!(b["platforms"][0]["broker"], Value::Null);

    // Without a provider, the add box says where to get one.
    let (_, l) = t
        .json(
            Method::POST,
            "/api/v1/channels/lookup",
            &auth,
            json!({"input": "instagram.com/nasa"}),
        )
        .await;
    assert_eq!(l["candidates"][0]["kind"], "instagram");
    assert_eq!(l["candidates"][0]["provider"]["available"], false);
    assert_eq!(l["notice_link"], "/settings/providers");
    assert!(
        l["notice"].as_str().unwrap().contains("Data providers"),
        "{l}"
    );
    let (_, l) = t
        .json(
            Method::POST,
            "/api/v1/channels/lookup",
            &auth,
            json!({"input": "r/space"}),
        )
        .await;
    assert!(
        l["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["kind"] != "reddit")
    );
    assert!(
        l["notice"].as_str().unwrap().contains("Data providers"),
        "{l}"
    );
    let (status, _) = t
        .json(
            Method::POST,
            "/api/v1/channels/preview",
            &auth,
            json!({"input": "ig:nasa"}),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    // Bad input changes nothing.
    let (status, _) = t
        .json(
            Method::PUT,
            "/api/v1/brokers",
            &auth,
            json!({"record_caps": {"brightdata": 6000}}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = t
        .json(
            Method::PUT,
            "/api/v1/brokers",
            &auth,
            json!({"keys": {"nope": "x"}}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, b) = t
        .json(
            Method::PUT,
            "/api/v1/brokers",
            &auth,
            json!({"keys": {"anyapi": "anyapi-key-123"}, "spend_cap_usd": 1.5}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{b}");
    assert!(
        !b.to_string().contains("anyapi-key-123"),
        "keys are never returned"
    );
    assert_eq!(b["spend_cap_usd"], 1.5);
    assert_eq!(b["platforms"][0]["broker"], "anyapi");

    // Test key: the free balance, then the cheapest call.
    let (status, test) = t
        .json(
            Method::POST,
            "/api/v1/brokers/anyapi/test",
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{test}");
    assert_eq!(test["ok"], true, "{test}");
    assert_eq!(test["account"]["balance_usd"], 9.5);
    assert!(
        test["summary"].as_str().unwrap().contains("@nasa (NASA)"),
        "{test}"
    );
    assert_eq!(test["cost_usd"], 0.00023);

    let (_, l) = t
        .json(
            Method::POST,
            "/api/v1/channels/lookup",
            &auth,
            json!({"input": "@nasa on instagram"}),
        )
        .await;
    let c = &l["candidates"][0];
    assert_eq!(c["provider"]["available"], true);
    assert_eq!(c["provider"]["est_cost_usd"], 0.0032);
    assert_eq!(l["notice"], Value::Null);

    let (status, p) = t
        .json(
            Method::POST,
            "/api/v1/channels/preview",
            &auth,
            json!({"spec": c["spec"]}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{p}");
    assert_eq!(p["posts"].as_array().unwrap().len(), 1);
    assert!(
        p["warnings"].to_string().contains("this call cost $0.0026"),
        "{p}"
    );
    let (status, ch) = t
        .json(
            Method::POST,
            "/api/v1/channels",
            &auth,
            json!({"spec": c["spec"]}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{ch}");
    assert_eq!(ch["brand"], "instagram");
    assert_eq!(ch["is_social"], true);

    let (_, list) = t
        .json(
            Method::GET,
            &format!("/api/v1/entries?channel_id={}", ch["id"]),
            &auth,
            Value::Null,
        )
        .await;
    let e = &list["entries"][0];
    assert_eq!(e["is_social"], true);
    assert_eq!(e["extra"]["type"], "instagram_post");
    let media = e["extra"]["media"][0]["url"].as_str().unwrap().to_owned();
    assert!(media.starts_with("/api/v1/media/"), "{e}");
    assert!(
        e["author_avatar"]
            .as_str()
            .unwrap()
            .starts_with("/api/v1/media/")
    );
    // The copy is served without a session (the token is the capability),
    // with ranges.
    let (status, _) = t.send(Method::GET, &media, &[], Body::empty()).await;
    assert_eq!(status, StatusCode::OK);
    let res = tower::ServiceExt::oneshot(
        t.app.clone(),
        axum::http::Request::builder()
            .uri(&media)
            .header("range", "bytes=0-3")
            .body(Body::empty())
            .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(res.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(res.headers()[header::CONTENT_TYPE], "image/jpeg");
    assert_eq!(res.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    let (status, _) = t
        .send(
            Method::GET,
            "/api/v1/media/00000000000000000000000000000000",
            &[],
            Body::empty(),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = t
        .send(
            Method::GET,
            "/api/v1/media/..%2F..%2Fetc",
            &[],
            Body::empty(),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Renewing media re-polls the channel.
    let (status, r) = t
        .json(
            Method::POST,
            &format!("/api/v1/entries/{}/media/refresh", e["id"]),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{r}");
    assert_eq!(r["entry"]["id"], e["id"]);

    let (_, u) = t
        .json(Method::GET, "/api/v1/brokers/usage", &auth, Value::Null)
        .await;
    let purposes: Vec<&str> = u["calls"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["purpose"].as_str().unwrap())
        .collect();
    assert_eq!(purposes, ["poll", "preview", "test"], "{u}");
    assert_eq!(u["by_broker"][0]["calls"], 3);

    // Reddit through AnyAPI: candidates come back, with a plan.
    let (_, l) = t
        .json(
            Method::POST,
            "/api/v1/channels/lookup",
            &auth,
            json!({"input": "r/space top day"}),
        )
        .await;
    let r = l["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["kind"] == "reddit")
        .unwrap()
        .clone();
    assert_eq!(r["spec"]["config"]["config"]["broker"], "auto");
    let (status, plan) = t
        .json(
            Method::POST,
            "/api/v1/brokers/plan",
            &auth,
            json!({"spec": r["spec"]}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{plan}");
    assert_eq!(plan["broker"], "anyapi");
    assert_eq!(plan["plan"]["fits"], true);
    assert_eq!(
        plan["plan"]["channels"][0]["label"],
        "r/space top of the week"
    );

    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn a_reddit_channel_set_aside_can_be_reactivated() {
    let (t, dir) = app_with_broker().await;
    let bearer = format!("Bearer {}", t.token().await);
    let auth = [("authorization", bearer.as_str())];
    let channel = t
        .store
        .create_typed_channel(
            1,
            "https://www.reddit.com/r/rust/#reddit:sort=hot&target.name=rust&target.type=subreddit",
            Some("r/rust"),
            Some("https://www.reddit.com/r/rust/"),
            "reddit",
            Some(r#"{"target": {"type": "subreddit", "name": "rust"}, "sort": "hot"}"#),
        )
        .await
        .unwrap();
    let uri = format!("/api/v1/channels/{}/reactivate", channel.id);
    let (status, body) = t.json(Method::POST, &uri, &auth, Value::Null).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    t.json(
        Method::PUT,
        "/api/v1/brokers",
        &auth,
        json!({"keys": {"anyapi": "anyapi-key-123"}}),
    )
    .await;
    let (status, ch) = t.json(Method::POST, &uri, &auth, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{ch}");
    assert_eq!(ch["unsupported"], Value::Null);
    assert_eq!(ch["config"]["broker"], "auto");
    // The lookup finds it as the same channel.
    let (_, l) = t
        .json(
            Method::POST,
            "/api/v1/channels/lookup",
            &auth,
            json!({"input": "r/rust"}),
        )
        .await;
    let r = l["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["kind"] == "reddit")
        .unwrap();
    assert_eq!(r["subscribed_channel_id"], channel.id);
    let _ = std::fs::remove_dir_all(dir);
}
