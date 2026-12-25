//! A local fake of AnyAPI and Bright Data's Reddit scraper, for trying the
//! data-provider features without an account. Answers with made-up posts
//! shaped like the providers' documented schemas, pointing at media files
//! from a folder.
//!
//! ```sh
//! cargo run -p sluice-brokers --example fake_broker -- 127.0.0.1:18112 /path/to/media
//! SLUICE_BROKER_BASE_URLS=anyapi=http://127.0.0.1:18112,brightdata=http://127.0.0.1:18112 \
//! SLUICE_FETCH_ALLOWLIST=127.0.0.1 sluice-server
//! ```
//!
//! Any key works except `bad`; the media folder should hold `img01.jpg`…
//! `img13.jpg`, `vid1.mp4`, `vid4.mp4`, `vid8.mp4`, `cover1.jpg`,
//! `cover4.jpg`, `cover8.jpg`, `avatar-*.png` (missing files answer 404).

use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};

#[derive(Clone)]
struct Fake {
    base: String,
    media: Arc<PathBuf>,
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

impl Fake {
    fn m(&self, file: &str) -> String {
        // Signed-looking, like the real CDNs.
        format!("{}/m/{file}?oe={}&_nc_sig=fake", self.base, now() + 86_400)
    }

    fn photo(&self, file: &str, w: u32, h: u32) -> Value {
        json!({"type": "photo", "url": self.m(file), "width": w, "height": h})
    }

    fn video(&self, poster: &str, file: &str, secs: f64) -> Value {
        json!({"type": "video", "url": self.m(poster), "videoUrl": self.m(file), "width": 720, "height": 1280, "durationSeconds": secs})
    }

    fn instagram(&self, handle: &str) -> Value {
        let t = now();
        let (name, avatar, posts): (&str, &str, Vec<(&str, Vec<Value>, &str, u64, u64)>) =
            match handle {
                "natgeo" => (
                    "National Geographic",
                    "avatar-natgeo.png",
                    vec![
                        (
                            "carousel_container",
                            vec![
                                self.photo("img08.jpg", 1279, 851),
                                self.photo("img09.jpg", 1279, 851),
                                self.photo("img10.jpg", 1279, 851),
                            ],
                            "Earth at night, seen from the station. Photos by @nasa astronauts #earth #photography",
                            640_000,
                            2100,
                        ),
                        (
                            "feed",
                            vec![self.photo("img13.jpg", 1280, 853)],
                            "Launch day at the Cape. #rocket",
                            410_000,
                            900,
                        ),
                        (
                            "clips",
                            vec![self.video("cover8.jpg", "vid8.mp4", 6.0)],
                            "Sixty seconds over the Sahara (well, six) #reels",
                            1_200_000,
                            5400,
                        ),
                    ],
                ),
                _ => (
                    "NASA",
                    "avatar-nasa.png",
                    vec![
                        (
                            "carousel_container",
                            vec![
                                self.photo("img01.jpg", 1280, 741),
                                self.photo("img02.jpg", 1280, 734),
                                self.photo("img03.jpg", 1280, 853),
                            ],
                            "Webb's first full-colour images, three years on. Swipe for the Cosmic Cliffs, Stephan's Quintet and the Southern Ring. #JWST #Webb with @esa and @csa_asc",
                            2_100_000,
                            10_400,
                        ),
                        (
                            "feed",
                            vec![self.photo("img07.jpg", 1280, 1280)],
                            "The Eagle Nebula in infrared, by our WISE mission. #nebula",
                            980_000,
                            3_100,
                        ),
                        (
                            "clips",
                            vec![self.video("cover1.jpg", "vid1.mp4", 6.0)],
                            "Fly into the Cosmic Cliffs 🌌 #JWST",
                            3_400_000,
                            21_000,
                        ),
                        (
                            "feed",
                            vec![self.photo("img05.jpg", 1280, 824)],
                            "JWST's view of a galaxy group, deep field edition.",
                            760_000,
                            1_900,
                        ),
                        (
                            "carousel_container",
                            vec![
                                self.photo("img11.jpg", 1279, 851),
                                self.photo("img12.jpg", 1280, 853),
                            ],
                            "Aboard the @iss: cameras ready for Earth observation #ISS",
                            540_000,
                            1_200,
                        ),
                        (
                            "feed",
                            vec![self.photo("img06.jpg", 1280, 716)],
                            "Three of our infrared telescopes, one view. Which is your favourite?",
                            610_000,
                            4_800,
                        ),
                    ],
                ),
            };
        let posts: Vec<Value> = posts
            .into_iter()
            .enumerate()
            .map(|(i, (kind, media, caption, likes, comments))| {
                let code = format!("{handle}{i:03}X");
                json!({
                    "id": format!("34{:017}", 1000 + i + if handle == "natgeo" { 100 } else { 0 }),
                    "url": if kind == "clips" { format!("https://www.instagram.com/reel/{code}/") } else { format!("https://www.instagram.com/p/{code}/") },
                    "shortcode": code,
                    "caption": caption,
                    "likes": likes,
                    "comments": comments,
                    "views": if kind == "clips" { json!(likes * 9) } else { Value::Null },
                    "createdUtc": t - (i as i64) * 7 * 3600 - 1800,
                    "username": handle,
                    "verified": true,
                    "displayName": name,
                    "avatarUrl": self.m(avatar),
                    "productType": kind,
                    "durationSeconds": if kind == "clips" { json!(6.0) } else { Value::Null },
                    "soundTitle": if kind == "clips" { json!("Original audio") } else { Value::Null },
                    "soundAuthor": if kind == "clips" { json!(handle) } else { Value::Null },
                    "media": media,
                })
            })
            .collect();
        json!({"output": {"found": true, "data": {"nextCursor": "fake-cursor", "posts": posts}}, "provider": "AnyAPI (fake)", "costUsd": 0.0026, "items": posts.len(), "replayed": false})
    }

    fn tiktok(&self, handle: &str) -> Value {
        let t = now();
        let videos = [
            (
                "vid4.mp4",
                "cover4.jpg",
                "Docking with the station, in real time 🚀 #ISS #space",
                "original sound",
                3_100_000u64,
            ),
            (
                "vid1.mp4",
                "cover1.jpg",
                "POV: you're a photon reaching Webb #JWST @esa",
                "Clair de Lune",
                9_400_000,
            ),
            (
                "big.mp4",
                "cover8.jpg",
                "The long version (too big to keep a copy of) #earth",
                "Ambient Earth",
                420_000,
            ),
        ];
        let videos: Vec<Value> = videos
            .iter()
            .enumerate()
            .map(|(i, (file, cover, caption, sound, views))| {
                let id = format!("74{:017}", 500 + i);
                json!({
                    "id": id,
                    "url": format!("https://www.tiktok.com/@{handle}/video/{id}"),
                    "caption": caption,
                    "views": views, "likes": views / 8, "comments": views / 600, "saves": views / 90, "shares": views / 300,
                    "createdUtc": t - (i as i64) * 20 * 3600 - 600,
                    "durationSeconds": 6,
                    "hashtags": [],
                    "authorHandle": handle, "authorName": "NASA", "authorImage": self.m("avatar-nasa.png"),
                    "image": self.m(cover), "videoUrl": self.m(file),
                    "soundTitle": sound, "soundAuthor": "NASA", "isPinned": i == 0,
                })
            })
            .collect();
        json!({"output": {"found": true, "data": {"nextCursor": null, "videos": videos}}, "provider": "AnyAPI (fake)", "costUsd": 0.00025, "items": videos.len(), "replayed": false})
    }

    fn reddit_posts(&self, sub: &str) -> Vec<Value> {
        let t = now();
        const AUTHORS: [&str; 5] = [
            "spacefan",
            "backyard_astro",
            "orbital_mech",
            "nightsky",
            "rocketeer",
        ];
        let p = |i: i64, title: &str, extra: Value| {
            let author = AUTHORS[i as usize % AUTHORS.len()];
            let id = format!("1x{i:04}{}", &sub[..sub.len().min(3)]);
            let mut v = json!({
                "id": format!("t3_{id}"),
                "title": title,
                "author": author,
                "authorAvatar": self.m("avatar-reddit.png"),
                "score": 18_000 / (i + 1),
                "numComments": 900 / (i + 1),
                "upvoteRatio": 0.97,
                "url": format!("https://www.reddit.com/r/{sub}/comments/{id}/post/"),
                "permalink": format!("/r/{sub}/comments/{id}/post/"),
                "createdUtc": t - i * 3 * 3600 - 300,
                "subreddit": sub,
                "subredditSubscribers": 26_000_000,
            });
            if let (Value::Object(o), Value::Object(e)) = (&mut v, extra) {
                o.extend(e);
            }
            v
        };
        vec![
            p(
                0,
                "Webb finds water vapour around a rocky exoplanet",
                json!({"url": "https://www.nasa.gov/news/", "flair": "News"}),
            ),
            p(
                1,
                "Saturn's moons from my backyard, 8\" Dobsonian",
                json!({"url": self.m("img10.jpg"), "flair": "Image", "media": [self.photo("img10.jpg", 1279, 851)]}),
            ),
            p(
                2,
                "Earth from the ISS: a gallery of last week's passes",
                json!({"flair": "Image", "media": [self.photo("img08.jpg", 1279, 851), self.photo("img09.jpg", 1279, 851), self.photo("img11.jpg", 1279, 851)]}),
            ),
            p(
                3,
                "What's the best beginner telescope under $300?",
                json!({"flair": "Discussion", "selftext": "I have **$300** and a dark-ish backyard. Options so far:\n\n- a 6\" Dobsonian\n- a 70 mm refractor\n\nWhich would you pick, and why? [Sky & Telescope's guide](https://skyandtelescope.org/) wasn't conclusive."}),
            ),
            p(
                4,
                "Docking timelapse (sped up)",
                json!({"flair": "Video", "media": [{"type": "video", "url": self.m("cover4.jpg"), "videoUrl": self.m("vid4.mp4"), "width": 720, "height": 1280, "durationSeconds": 6}]}),
            ),
            p(
                5,
                "Starship flight recap and what's next",
                json!({"url": "https://spacenews.com/", "flair": "News"}),
            ),
        ]
    }
}

async fn run(
    State(f): State<Fake>,
    Path(sku): Path<String>,
    headers: HeaderMap,
    body: String,
) -> impl IntoResponse {
    let key = headers
        .get("x-api-key")
        .and_then(|v| v.to_str().ok())
        .or_else(|| {
            headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .map(|v| v.trim_start_matches("Bearer "))
        })
        .unwrap_or("");
    if key.is_empty() || key == "bad" {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "this API key is disabled", "code": "unauthorized"})),
        )
            .into_response();
    }
    let input: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    let handle = input["handle"]
        .as_str()
        .unwrap_or("nasa")
        .to_ascii_lowercase();
    let out = match sku.as_str() {
        "instagram.user_posts" => f.instagram(&handle),
        "tiktok.profile_videos" => f.tiktok(&handle),
        "instagram.profile" | "tiktok.profile" => {
            json!({"output": {"found": true, "data": {"handle": handle, "displayName": if handle == "nasa" { "NASA" } else { "National Geographic" }, "followers": 97_400_000, "following": 78, "verified": true, "avatarUrl": f.m("avatar-nasa.png")}}, "provider": "AnyAPI (fake)", "costUsd": 0.00023, "items": 1})
        }
        "reddit.subreddit_posts" => {
            let sub = input["subreddit"].as_str().unwrap_or("space").to_owned();
            let limit = input["limit"].as_u64().unwrap_or(25) as usize;
            let posts: Vec<Value> = f.reddit_posts(&sub).into_iter().take(limit).collect();
            json!({"output": {"found": true, "data": {"posts": posts, "nextCursor": null}}, "provider": "AnyAPI (fake)", "costUsd": 0.0012, "items": posts.len()})
        }
        _ => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({"error": format!("unknown sku {sku}")})),
            )
                .into_response();
        }
    };
    if handle == "doesnotexist" {
        return Json(json!({"output": {"found": false, "data": null, "reason": "not_found"}, "provider": "AnyAPI (fake)", "costUsd": 0, "items": 0})).into_response();
    }
    Json(out).into_response()
}

async fn scrape(State(f): State<Fake>, headers: HeaderMap, body: String) -> impl IntoResponse {
    if headers.get("authorization").and_then(|v| v.to_str().ok()) == Some("Bearer bad") {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "User authentication is required"})),
        )
            .into_response();
    }
    let input: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    let url = input["input"][0]["url"]
        .as_str()
        .unwrap_or("https://www.reddit.com/r/space/");
    let sub = url
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("space")
        .to_owned();
    let limit = input["limit_per_input"].as_u64().unwrap_or(25) as usize;
    let records: Vec<Value> = f
        .reddit_posts(&sub)
        .into_iter()
        .take(limit)
        .map(|p| {
            let photos: Vec<Value> = p["media"].as_array().map(|m| m.iter().filter(|x| x["type"] == "photo").map(|x| x["url"].clone()).collect()).unwrap_or_default();
            let videos: Vec<Value> = p["media"].as_array().map(|m| m.iter().filter_map(|x| x.get("videoUrl").cloned()).collect()).unwrap_or_default();
            let link = p["url"].as_str().filter(|u| !u.contains("reddit.com") && !u.contains("/m/")).map(|u| vec![json!(u)]).unwrap_or_default();
            json!({
                "post_id": p["id"], "url": format!("https://www.reddit.com{}", p["permalink"].as_str().unwrap_or("")),
                "user_posted": p["author"], "title": p["title"], "description": p.get("selftext").cloned().unwrap_or(json!("")),
                "num_upvotes": p["score"], "num_comments": p["numComments"],
                "date_posted": chrono::DateTime::from_timestamp(p["createdUtc"].as_i64().unwrap_or(0), 0).map(|d| d.to_rfc3339()),
                "tag": p.get("flair").cloned().unwrap_or(Value::Null), "community_name": sub, "community_members_num": 26_000_000,
                "photos": photos, "videos": videos, "embedded_links": link, "author_icon": p["authorAvatar"],
            })
        })
        .collect();
    Json(Value::Array(records)).into_response()
}

async fn media(State(f): State<Fake>, Path(file): Path<String>) -> impl IntoResponse {
    if file == "big.mp4" {
        // Larger than Sluice keeps a copy of (25 MB by default).
        return (
            [(header::CONTENT_TYPE, "video/mp4")],
            vec![0u8; 30 * 1024 * 1024],
        )
            .into_response();
    }
    if file.contains('/') || file.contains("..") {
        return StatusCode::NOT_FOUND.into_response();
    }
    match tokio::fs::read(f.media.join(&file)).await {
        Ok(bytes) => {
            let mime = match file.rsplit('.').next() {
                Some("mp4") => "video/mp4",
                Some("png") => "image/png",
                _ => "image/jpeg",
            };
            ([(header::CONTENT_TYPE, mime)], bytes).into_response()
        }
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

#[tokio::main]
async fn main() {
    let mut args = std::env::args().skip(1);
    let addr = args.next().unwrap_or_else(|| "127.0.0.1:18112".into());
    let media_dir = PathBuf::from(args.next().unwrap_or_else(|| ".".into()));
    let fake = Fake {
        base: format!("http://{addr}"),
        media: Arc::new(media_dir),
    };
    let app = Router::new()
        .route("/v1/run/{sku}", post(run))
        .route("/v1/balance", get(|| async { Json(json!({"usd": 0.1})) }))
        .route("/datasets/v3/scrape", post(scrape))
        .route(
            "/trials/free_tier",
            get(|| async { Json(json!({"remaining": 4980, "total": 5000})) }),
        )
        .route("/m/{file}", get(media))
        .with_state(fake);
    let listener = tokio::net::TcpListener::bind(&addr).await.expect("bind");
    eprintln!("fake broker on http://{addr}");
    axum::serve(listener, app).await.expect("serve");
}
