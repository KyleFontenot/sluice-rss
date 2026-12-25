//! Discover: editions from the candidate pool, reactions, the interest
//! profile, follow prompts and suggestions, following, hiding, and
//! adaptive proportions. The pool's network use is off: posts are stored
//! straight into catalog sources.

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};
use sluice_core::time;
use sluice_store::{NewDiscoverPost, NewDiscoverSource};

use crate::tests::{TestApp, feed_server};

/// Stores three posts in each of the first sources of every interest.
async fn fill_pool(t: &TestApp) -> Vec<(i64, String, String)> {
    t.engine.sync_discover_catalog().await.unwrap();
    let sources = t.store.discover_sources().await.unwrap();
    let mut seen = std::collections::HashMap::new();
    let mut used = Vec::new();
    for s in &sources {
        let primary = s.interests()[0].clone();
        let n = seen.entry(primary.clone()).or_insert(0);
        if *n >= 2 {
            continue;
        }
        *n += 1;
        let posts: Vec<NewDiscoverPost> = (0..3)
            .map(|i| NewDiscoverPost {
                guid: format!("{}-{i}", s.key),
                url: format!("https://{}.example/{i}", s.key),
                title: format!("{primary} story {i} from {}", s.title),
                content: format!("<p>All about {primary}: a {primary} thing, number {i}.</p>"),
                enclosures: "[]".into(),
                keywords: json!([primary, format!("{primary}word")]).to_string(),
                words: 300,
                published_at: time::format(time::now() - chrono::Duration::hours(i64::from(i) + 1)),
                ..NewDiscoverPost::default()
            })
            .collect();
        t.store.insert_discover_posts(s.id, &posts).await.unwrap();
        used.push((s.id, s.key.clone(), primary));
    }
    used
}

fn items(body: &Value) -> &Vec<Value> {
    body["items"].as_array().unwrap()
}

#[tokio::test]
async fn editions_learn_from_reactions_and_recommend_sources() {
    let t = TestApp::new().await;
    t.engine.set_discover_polling(false);
    let bearer = format!("Bearer {}", t.token().await);
    let auth = [("authorization", bearer.as_str())];
    let used = fill_pool(&t).await;

    // A first edition: mostly tests, every story with a reason.
    let (status, ed) = t
        .json(Method::GET, "/api/v1/discover/edition", &auth, Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK, "{ed}");
    assert_eq!(items(&ed).len(), 24);
    assert!(ed["edition"]["explore_share"].as_f64().unwrap() > 0.8);
    let first = &items(&ed)[0];
    assert!(
        first["reason"]["text"]
            .as_str()
            .unwrap()
            .starts_with("Trying something new")
    );
    assert!(
        first["post"]["channel_id"].as_i64().unwrap() < 0,
        "never a real channel"
    );
    assert_eq!(first["post"]["status"], "unread");
    assert!(first["source"]["title"].is_string());
    // The same edition until it's a day old.
    let (_, again) = t
        .json(Method::GET, "/api/v1/discover/edition", &auth, Value::Null)
        .await;
    assert_eq!(again["edition"]["id"], ed["edition"]["id"]);

    // Like two posts of one source: a follow prompt.
    let liked = items(&ed)
        .iter()
        .find(|i| i["post"]["title"].as_str().unwrap().contains("story"))
        .unwrap();
    let source_id = liked["source"]["id"].as_i64().unwrap();
    let interest = liked["source"]["interests"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let posts = t.store.discover_source_posts(source_id, 3).await.unwrap();
    let (status, r) = t
        .json(
            Method::POST,
            "/api/v1/discover/signals",
            &auth,
            json!({"signals": [
                {"post_id": posts[0].id, "kind": "more"},
                {"post_id": posts[0].id, "kind": "open"},
                {"post_id": posts[0].id, "kind": "dwell", "seconds": 90},
                {"post_id": posts[1].id, "kind": "more"},
            ]}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{r}");
    assert_eq!(r["accepted"], 4);
    assert_eq!(r["follow_prompt"]["source"]["id"], source_id);
    assert!(
        r["follow_prompt"]["reasons"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("You liked")
    );

    // A thumb pressed again with undo goes; the opposite thumb replaces it.
    let (_, r) = t
        .json(
            Method::POST,
            "/api/v1/discover/signals",
            &auth,
            json!({"signals": [{"post_id": posts[1].id, "kind": "less"}]}),
        )
        .await;
    assert_eq!(r["accepted"], 1);
    t.json(
        Method::POST,
        "/api/v1/discover/signals",
        &auth,
        json!({"signals": [{"post_id": posts[1].id, "kind": "more"}]}),
    )
    .await;
    let (_, p) = t
        .json(
            Method::GET,
            &format!("/api/v1/discover/posts/{}", posts[1].id),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(p["reaction"], "more");

    // Dislike another interest.
    let other = used.iter().find(|(_, _, i)| *i != interest).unwrap();
    let other_posts = t.store.discover_source_posts(other.0, 3).await.unwrap();
    t.json(Method::POST, "/api/v1/discover/signals", &auth,
        json!({"signals": other_posts.iter().map(|p| json!({"post_id": p.id, "kind": "less"})).collect::<Vec<_>>()}))
        .await;

    // The profile says so.
    let (status, me) = t
        .json(
            Method::GET,
            "/api/v1/discover/interests",
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let label = sluice_discover::catalog::bundled().label(&interest);
    assert!(me["summary"].as_str().unwrap().contains(&label), "{me}");
    assert_eq!(me["liked"][0]["feature"], format!("t:{interest}"));
    assert!(
        me["disliked"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["feature"] == format!("t:{}", other.2))
    );
    assert!(me["stats"]["explicit"].as_u64().unwrap() >= 5);

    // A new edition leads with what was liked and leaves out the dislike.
    let (status, ed2) = t
        .json(
            Method::POST,
            "/api/v1/discover/editions",
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(ed2["edition"]["number"], 2);
    let lead = &items(&ed2)[0];
    assert_eq!(lead["mode"], "exploit", "{lead}");
    assert!(
        lead["source"]["interests"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["id"] == interest.as_str())
    );
    assert!(!items(&ed2).iter().any(|i| i["source"]["id"] == other.0));
    assert!(
        items(&ed2).iter().any(|i| i["mode"] == "explore"),
        "keeps testing"
    );
    assert!(
        ed2["follow_prompts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["source"]["id"] == source_id)
    );

    // Suggestions: the liked source first, with its reasons.
    let (_, s) = t
        .json(
            Method::GET,
            "/api/v1/discover/suggestions",
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(s["suggestions"][0]["source"]["id"], source_id, "{s}");
    assert_eq!(s["suggestions"][0]["recent"].as_array().unwrap().len(), 3);

    // Mute the liked interest: gone from the next edition.
    let (status, _) = t
        .json(
            Method::PUT,
            "/api/v1/discover/interests",
            &auth,
            json!({"feature": format!("t:{interest}"), "action": "mute"}),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, ed3) = t
        .json(
            Method::POST,
            "/api/v1/discover/editions",
            &auth,
            Value::Null,
        )
        .await;
    assert!(
        !items(&ed3)
            .iter()
            .any(|i| i["source"]["interests"][0]["id"] == interest.as_str())
    );
    let (status, _) = t
        .json(
            Method::PUT,
            "/api/v1/discover/interests",
            &auth,
            json!({"feature": "t:nonsense", "action": "boost"}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Hide a source; dismiss a prompt; both can be undone or listed.
    let (status, _) = t
        .json(
            Method::POST,
            &format!("/api/v1/discover/sources/{}/hide", other.0),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, hidden) = t
        .json(
            Method::GET,
            "/api/v1/discover/sources?state=hidden",
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(hidden["sources"][0]["id"], other.0);
    t.json(
        Method::DELETE,
        &format!("/api/v1/discover/sources/{}/hide", other.0),
        &auth,
        Value::Null,
    )
    .await;
    let (_, hidden) = t
        .json(
            Method::GET,
            "/api/v1/discover/sources?state=hidden",
            &auth,
            Value::Null,
        )
        .await;
    assert!(hidden["sources"].as_array().unwrap().is_empty());
    t.json(
        Method::POST,
        &format!("/api/v1/discover/sources/{source_id}/dismiss"),
        &auth,
        Value::Null,
    )
    .await;
    let (_, ed4) = t
        .json(
            Method::POST,
            "/api/v1/discover/editions",
            &auth,
            Value::Null,
        )
        .await;
    assert!(ed4["follow_prompts"].as_array().unwrap().is_empty());

    // Errors.
    let (status, _) = t
        .json(
            Method::POST,
            "/api/v1/discover/signals",
            &auth,
            json!({"signals": [{"post_id": 1, "kind": "explode"}]}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = t
        .json(
            Method::POST,
            "/api/v1/discover/signals",
            &auth,
            json!({"signals": [{"kind": "open"}]}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = t
        .json(
            Method::GET,
            "/api/v1/discover/posts/999999",
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Forget everything.
    let (status, _) = t
        .json(
            Method::DELETE,
            "/api/v1/discover/profile",
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, me) = t
        .json(
            Method::GET,
            "/api/v1/discover/interests",
            &auth,
            Value::Null,
        )
        .await;
    assert!(me["summary"].is_null());
    assert_eq!(me["stats"]["signals"], 0);
}

#[tokio::test]
async fn following_a_linked_source_and_adaptive_feeds() {
    let t = TestApp::new().await;
    t.engine.set_discover_polling(false);
    let bearer = format!("Bearer {}", t.token().await);
    let auth = [("authorization", bearer.as_str())];
    let user = t.store.user_by_username("kyle").await.unwrap().unwrap();
    let feed_url = feed_server().await;

    // A source found through the user's channels, served locally.
    let source_id = t
        .store
        .add_linked_source(
            user.id,
            &NewDiscoverSource {
                key: "linked:kb".into(),
                origin: "linked".into(),
                kind: "rss".into(),
                title: "Keyboard Weekly".into(),
                input: feed_url.clone(),
                interests: vec!["linked".into()],
                ..NewDiscoverSource::default()
            },
            "Some blog",
            3,
        )
        .await
        .unwrap();
    let (_, src) = t
        .json(
            Method::GET,
            &format!("/api/v1/discover/sources/{source_id}"),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(src["source"]["linked_from"]["from"], "Some blog");
    assert_eq!(src["source"]["origin"], "linked");

    let (_, feeds) = t
        .json(Method::GET, "/api/v1/feeds", &auth, Value::Null)
        .await;
    let feed_id = feeds["feeds"][0]["id"].as_i64().unwrap();
    let (status, followed) = t
        .json(
            Method::POST,
            &format!("/api/v1/discover/sources/{source_id}/follow"),
            &auth,
            json!({"feed_ids": [feed_id]}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{followed}");
    assert_eq!(followed["source"]["state"], "followed");
    let channel_id = followed["channel"]["id"].as_i64().unwrap();
    assert_eq!(followed["channel"]["feed_ids"], json!([feed_id]));
    // Following again finds the channel.
    let (status, again) = t
        .json(
            Method::POST,
            &format!("/api/v1/discover/sources/{source_id}/follow"),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(again["channel"]["id"], channel_id);
    // Followed sources can't be hidden.
    let (status, _) = t
        .json(
            Method::POST,
            &format!("/api/v1/discover/sources/{source_id}/hide"),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Another user never sees it.
    let other = t.store.create_user("other", "x", false).await.unwrap();
    assert!(
        t.store
            .discover_candidates(other.id, "2000-01-01T00:00:00.000Z", 3, 5)
            .await
            .unwrap()
            .is_empty()
    );

    // Adaptive proportions: off by default; reading a channel's posts nudges it.
    let (_, a) = t
        .json(
            Method::GET,
            &format!("/api/v1/feeds/{feed_id}/adaptive"),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(a["enabled"], false);
    let (_, entries) = t
        .json(
            Method::GET,
            &format!("/api/v1/entries?channel_id={channel_id}"),
            &auth,
            Value::Null,
        )
        .await;
    let signals: Vec<Value> = entries["entries"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|e| {
            [
                json!({"entry_id": e["id"], "kind": "dwell", "seconds": 120}),
                json!({"entry_id": e["id"], "kind": "star"}),
            ]
        })
        .collect();
    let (status, r) = t
        .json(
            Method::POST,
            "/api/v1/discover/signals",
            &auth,
            json!({"signals": signals}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{r}");
    let (_, a) = t
        .json(
            Method::PUT,
            &format!("/api/v1/feeds/{feed_id}/adaptive"),
            &auth,
            json!({"enabled": true}),
        )
        .await;
    assert_eq!(a["enabled"], true);
    let c = &a["channels"][0];
    assert_eq!(c["channel_id"], channel_id);
    assert!(c["factor"].as_f64().unwrap() > 1.0, "{a}");
    assert!(c["factor"].as_f64().unwrap() <= 1.0 + sluice_discover::adaptive::MAX_NUDGE + 1e-9);
    let (status, stream) = t
        .json(
            Method::GET,
            &format!("/api/v1/feeds/{feed_id}/stream"),
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(stream["entries"].as_array().unwrap().len(), 3);
    let (status, _) = t
        .json(
            Method::GET,
            "/api/v1/feeds/99999/adaptive",
            &auth,
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
