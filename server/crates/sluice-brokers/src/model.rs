//! Posts as brokers return them, normalised. The field names follow
//! AnyAPI's schemas (camelCase); other brokers map their records onto these.
//! Every field a schema marks optional is optional here too, and unknown
//! fields are ignored, so a broker adding fields never breaks parsing.

use serde::{Deserialize, Deserializer, Serialize};

/// A number that may come as a number, a numeric string or null.
fn lenient_u64<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    let v = Option::<serde_json::Value>::deserialize(d)?;
    Ok(match v {
        Some(serde_json::Value::Number(n)) => n
            .as_u64()
            .or_else(|| n.as_f64().filter(|f| *f >= 0.0).map(|f| f as u64)),
        Some(serde_json::Value::String(s)) => s.trim().parse().ok(),
        _ => None,
    })
}

fn lenient_i64<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    let v = Option::<serde_json::Value>::deserialize(d)?;
    Ok(match v {
        Some(serde_json::Value::Number(n)) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Some(serde_json::Value::String(s)) => s.trim().parse().ok(),
        _ => None,
    })
}

fn lenient_f64<'de, D: Deserializer<'de>>(d: D) -> Result<Option<f64>, D::Error> {
    let v = Option::<serde_json::Value>::deserialize(d)?;
    Ok(match v {
        Some(serde_json::Value::Number(n)) => n.as_f64(),
        Some(serde_json::Value::String(s)) => s.trim().parse().ok(),
        _ => None,
    })
}

/// Seconds since the epoch, or an ISO 8601 string (some examples use
/// `createdAt`).
fn lenient_time<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    let v = Option::<serde_json::Value>::deserialize(d)?;
    Ok(match v {
        Some(serde_json::Value::Number(n)) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Some(serde_json::Value::String(s)) => s.trim().parse::<i64>().ok().or_else(|| {
            chrono::DateTime::parse_from_rfc3339(s.trim())
                .ok()
                .map(|t| t.timestamp())
        }),
        _ => None,
    })
}

fn lenient_string<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let v = Option::<serde_json::Value>::deserialize(d)?;
    Ok(match v {
        Some(serde_json::Value::String(s)) => s,
        Some(serde_json::Value::Number(n)) => n.to_string(),
        _ => String::new(),
    })
}

fn strings<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    let v = Option::<serde_json::Value>::deserialize(d)?;
    Ok(match v {
        Some(serde_json::Value::Array(items)) => items
            .into_iter()
            .filter_map(|i| match i {
                serde_json::Value::String(s) => Some(s),
                // `taggedUsers: [{username}]` and the like.
                serde_json::Value::Object(o) => o
                    .get("username")
                    .or_else(|| o.get("handle"))
                    .or_else(|| o.get("name"))
                    .and_then(|v| v.as_str())
                    .map(str::to_owned),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    })
}

/// A photo, video or GIF of a post.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Media {
    /// `photo`, `video` or `gif`.
    #[serde(default = "photo", rename = "type")]
    pub kind: String,
    /// The image (for a video, its poster).
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub video_url: Option<String>,
    #[serde(default, deserialize_with = "lenient_u64")]
    pub width: Option<u64>,
    #[serde(default, deserialize_with = "lenient_u64")]
    pub height: Option<u64>,
    #[serde(default, deserialize_with = "lenient_f64")]
    pub duration_seconds: Option<f64>,
}

fn photo() -> String {
    "photo".into()
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstagramPost {
    #[serde(deserialize_with = "lenient_string")]
    pub id: String,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub caption: Option<String>,
    #[serde(default, deserialize_with = "lenient_u64")]
    pub likes: Option<u64>,
    #[serde(default, deserialize_with = "lenient_u64")]
    pub comments: Option<u64>,
    #[serde(default, deserialize_with = "lenient_u64")]
    pub views: Option<u64>,
    #[serde(default, alias = "createdAt", deserialize_with = "lenient_time")]
    pub created_utc: Option<i64>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub verified: Option<bool>,
    #[serde(default)]
    pub avatar_url: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default, deserialize_with = "strings")]
    pub hashtags: Vec<String>,
    #[serde(default, deserialize_with = "strings")]
    pub mentions: Vec<String>,
    #[serde(default)]
    pub media: Vec<Media>,
    #[serde(default)]
    pub shortcode: Option<String>,
    /// `feed`, `carousel_container`, `clips` (a Reel), `igtv`...
    #[serde(default)]
    pub product_type: Option<String>,
    #[serde(default, deserialize_with = "lenient_f64")]
    pub duration_seconds: Option<f64>,
    #[serde(default, deserialize_with = "strings")]
    pub tagged_users: Vec<String>,
    #[serde(default)]
    pub is_pinned: Option<bool>,
    #[serde(default)]
    pub alt_text: Option<String>,
    #[serde(default)]
    pub sound_title: Option<String>,
    #[serde(default)]
    pub sound_author: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TiktokVideo {
    #[serde(deserialize_with = "lenient_string")]
    pub id: String,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub caption: Option<String>,
    #[serde(default, deserialize_with = "lenient_u64")]
    pub views: Option<u64>,
    #[serde(default, deserialize_with = "lenient_u64")]
    pub likes: Option<u64>,
    #[serde(default, deserialize_with = "lenient_u64")]
    pub comments: Option<u64>,
    #[serde(default, deserialize_with = "lenient_u64")]
    pub saves: Option<u64>,
    #[serde(default, deserialize_with = "lenient_u64")]
    pub shares: Option<u64>,
    #[serde(default, alias = "createdAt", deserialize_with = "lenient_time")]
    pub created_utc: Option<i64>,
    #[serde(default, deserialize_with = "lenient_f64")]
    pub duration_seconds: Option<f64>,
    #[serde(default, deserialize_with = "strings")]
    pub hashtags: Vec<String>,
    #[serde(default)]
    pub author_handle: Option<String>,
    #[serde(default)]
    pub author_name: Option<String>,
    #[serde(default)]
    pub author_image: Option<String>,
    #[serde(default)]
    pub author_verified: Option<bool>,
    /// The cover image (signed, short-lived, often HEIC).
    #[serde(default)]
    pub image: Option<String>,
    /// The video file (signed, expires within about a day).
    #[serde(default)]
    pub video_url: Option<String>,
    #[serde(default)]
    pub sound_title: Option<String>,
    #[serde(default)]
    pub sound_author: Option<String>,
    #[serde(default)]
    pub is_pinned: Option<bool>,
    /// Some schemas nest the author (`author: {handle, name, image}`) and
    /// the sound (`sound: {title, author}`).
    #[serde(default)]
    pub author: Option<serde_json::Value>,
    #[serde(default)]
    pub sound: Option<serde_json::Value>,
}

impl TiktokVideo {
    fn nested(v: &Option<serde_json::Value>, keys: &[&str]) -> Option<String> {
        let o = v.as_ref()?.as_object()?;
        keys.iter()
            .find_map(|k| o.get(*k).and_then(|x| x.as_str()))
            .map(str::to_owned)
    }

    /// Flattens the nested `author` and `sound` objects into the flat fields.
    pub fn normalise(mut self) -> Self {
        if self.author_handle.is_none() {
            self.author_handle = Self::nested(&self.author, &["handle", "Handle", "uniqueId"]);
        }
        if self.author_name.is_none() {
            self.author_name = Self::nested(&self.author, &["name", "Name", "nickname"]);
        }
        if self.author_image.is_none() {
            self.author_image = Self::nested(&self.author, &["image", "Image", "avatar"]);
        }
        if self.author_verified.is_none() {
            self.author_verified = self
                .author
                .as_ref()
                .and_then(|a| a.get("verified").or_else(|| a.get("Verified")))
                .and_then(serde_json::Value::as_bool);
        }
        if self.sound_title.is_none() {
            self.sound_title = Self::nested(&self.sound, &["title", "Title"]);
        }
        if self.sound_author.is_none() {
            self.sound_author = Self::nested(&self.sound, &["author", "Author"]);
        }
        self
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RedditPost {
    #[serde(deserialize_with = "lenient_string")]
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub selftext: Option<String>,
    /// The destination (a link post) or the post itself / its media.
    #[serde(default)]
    pub url: Option<String>,
    /// `/r/x/comments/id/slug/`.
    #[serde(default)]
    pub permalink: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub author_avatar: Option<String>,
    #[serde(default, deserialize_with = "lenient_time")]
    pub created_utc: Option<i64>,
    #[serde(default, deserialize_with = "lenient_i64")]
    pub score: Option<i64>,
    #[serde(default, deserialize_with = "lenient_u64")]
    pub num_comments: Option<u64>,
    #[serde(default, deserialize_with = "lenient_f64")]
    pub upvote_ratio: Option<f64>,
    #[serde(default)]
    pub subreddit: Option<String>,
    #[serde(default, deserialize_with = "lenient_u64")]
    pub subreddit_subscribers: Option<u64>,
    #[serde(default)]
    pub flair: Option<String>,
    #[serde(default)]
    pub nsfw: Option<bool>,
    #[serde(default)]
    pub media: Vec<Media>,
}

/// An account's profile.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    #[serde(default, deserialize_with = "lenient_string")]
    pub handle: String,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub bio: Option<String>,
    #[serde(default)]
    pub avatar_url: Option<String>,
    #[serde(default, deserialize_with = "lenient_u64")]
    pub followers: Option<u64>,
    #[serde(default, deserialize_with = "lenient_u64")]
    pub following: Option<u64>,
    #[serde(default)]
    pub verified: Option<bool>,
    #[serde(default)]
    pub private: Option<bool>,
}
