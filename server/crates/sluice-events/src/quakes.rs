//! Earthquakes from the USGS real-time GeoJSON feeds
//! (<https://earthquake.usgs.gov/earthquakes/feed/v1.0/geojson.php>):
//! public domain, no key, regenerated every minute.
//!
//! The feed read is the smallest that covers the minimum magnitude (past
//! day: `all`, `1.0`, `2.5`, `4.5`; `significant_week` for significant
//! quakes); an area is filtered here by distance. One post per quake, with
//! guid `quake:<id>`: when USGS revises a quake (its `updated` time
//! moves), the post is updated in place, and marked unread again when the
//! revision matters (magnitude up by 0.3 or more, a PAGER alert or a
//! tsunami flag that wasn't there).
//!
//! Map: for quakes USGS made a ShakeMap for (strong ones), the post shows
//! USGS's own intensity map image; there's no third-party tile service.

use std::collections::BTreeMap;

use chrono::{DateTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::html::{esc, facts, link, num};
use crate::http;
use crate::{Context, EventError, EventItem, QuakesConfig, Refresh};

/// Quakes posted by a first check (the newest).
const FIRST_POSTS: usize = 5;
/// Quakes posted by one check.
const MAX_POSTS: usize = 25;
/// Detail lookups (for the map) per check.
const MAX_DETAILS: usize = 4;

/// One quake as the summary feed gives it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Quake {
    pub id: String,
    pub mag: Option<f64>,
    pub mag_type: Option<String>,
    pub place: Option<String>,
    pub title: String,
    pub time: DateTime<Utc>,
    pub updated: i64,
    pub url: String,
    pub detail: Option<String>,
    pub felt: Option<i64>,
    pub cdi: Option<f64>,
    pub mmi: Option<f64>,
    pub alert: Option<String>,
    pub status: Option<String>,
    pub tsunami: bool,
    pub sig: Option<i64>,
    pub lon: f64,
    pub lat: f64,
    pub depth_km: f64,
}

/// Reads a summary feed.
pub fn parse_feed(json: &Value) -> Vec<Quake> {
    json.get("features")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|f| {
            let p = f.get("properties")?;
            let coords = f.pointer("/geometry/coordinates")?.as_array()?;
            let at = |i: usize| coords.get(i).and_then(Value::as_f64);
            let s = |k: &str| p.get(k).and_then(Value::as_str).map(str::to_owned);
            Some(Quake {
                id: f.get("id")?.as_str()?.to_owned(),
                mag: p.get("mag").and_then(Value::as_f64),
                mag_type: s("magType"),
                place: s("place"),
                title: s("title").unwrap_or_else(|| "Earthquake".into()),
                time: Utc
                    .timestamp_millis_opt(p.get("time")?.as_i64()?)
                    .single()?,
                updated: p.get("updated").and_then(Value::as_i64).unwrap_or(0),
                url: s("url").unwrap_or_default(),
                detail: s("detail"),
                felt: p.get("felt").and_then(Value::as_i64),
                cdi: p.get("cdi").and_then(Value::as_f64),
                mmi: p.get("mmi").and_then(Value::as_f64),
                alert: s("alert"),
                status: s("status"),
                tsunami: p.get("tsunami").and_then(Value::as_i64).unwrap_or(0) == 1,
                sig: p.get("sig").and_then(Value::as_i64),
                lon: at(0)?,
                lat: at(1)?,
                depth_km: at(2).unwrap_or(0.0),
            })
        })
        .collect()
}

/// The summary feed for a config.
pub fn feed_url(c: &QuakesConfig) -> String {
    let name = if c.significant_only {
        "significant_week"
    } else if c.min_magnitude >= 4.5 {
        "4.5_day"
    } else if c.min_magnitude >= 2.5 {
        "2.5_day"
    } else if c.min_magnitude >= 1.0 {
        "1.0_day"
    } else {
        "all_day"
    };
    format!("https://earthquake.usgs.gov/earthquakes/feed/v1.0/summary/{name}.geojson")
}

/// Great-circle distance in km.
pub fn distance_km(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    let (p1, p2) = (lat1.to_radians(), lat2.to_radians());
    let dp = (lat2 - lat1).to_radians();
    let dl = (lon2 - lon1).to_radians();
    let a = (dp / 2.0).sin().powi(2) + p1.cos() * p2.cos() * (dl / 2.0).sin().powi(2);
    6371.0 * 2.0 * a.sqrt().atan2((1.0 - a).sqrt())
}

/// The quakes the config asks for, newest first, with their distance from
/// the area's centre.
pub fn select(c: &QuakesConfig, quakes: Vec<Quake>) -> Vec<(Quake, Option<f64>)> {
    let mut out: Vec<(Quake, Option<f64>)> = quakes
        .into_iter()
        .filter(|q| q.mag.unwrap_or(-9.0) >= c.min_magnitude - 1e-9)
        .filter_map(|q| match &c.area {
            None => Some((q, None)),
            Some(a) => {
                let d = distance_km(a.lat, a.lon, q.lat, q.lon);
                (d <= a.radius_km).then_some((q, Some(d)))
            }
        })
        .collect();
    out.sort_by_key(|a| std::cmp::Reverse(a.0.time));
    out
}

/// What a check remembers: each quake posted, by id.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct QuakeState {
    #[serde(default)]
    pub posted: BTreeMap<String, Posted>,
    #[serde(default)]
    pub started: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Posted {
    pub updated: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mag: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alert: Option<String>,
    #[serde(default)]
    pub tsunami: bool,
    /// Quake time (ms), to forget old ones.
    pub time: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub map: Option<String>,
}

fn alert_rank(a: Option<&str>) -> u8 {
    match a {
        Some("green") => 1,
        Some("yellow") => 2,
        Some("orange") => 3,
        Some("red") => 4,
        _ => 0,
    }
}

/// Whether a revision deserves the user's attention again.
pub fn revision_matters(before: &Posted, q: &Quake) -> bool {
    q.mag.unwrap_or(0.0) - before.mag.unwrap_or(0.0) >= 0.3 - 1e-9
        || alert_rank(q.alert.as_deref()) > alert_rank(before.alert.as_deref())
        || (q.tsunami && !before.tsunami)
}

fn compass(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> &'static str {
    let (p1, p2) = (lat1.to_radians(), lat2.to_radians());
    let dl = (lon2 - lon1).to_radians();
    let y = dl.sin() * p2.cos();
    let x = p1.cos() * p2.sin() - p1.sin() * p2.cos() * dl.cos();
    let deg = (y.atan2(x).to_degrees() + 360.0) % 360.0;
    ["N", "NE", "E", "SE", "S", "SW", "W", "NW"][((deg + 22.5) / 45.0) as usize % 8]
}

pub fn item(
    c: &QuakesConfig,
    q: &Quake,
    distance: Option<f64>,
    map: Option<&str>,
    revised: bool,
    notable: bool,
) -> EventItem {
    let mag = q.mag.map(|m| num(m, 1)).unwrap_or_else(|| "?".into());
    let time = q.time.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let alert = q.alert.as_deref().map(|a| a.to_uppercase());
    let away = match (distance, &c.area) {
        (Some(d), Some(a)) => Some(format!(
            "{} km {} of {}",
            num(d, 0),
            compass(a.lat, a.lon, q.lat, q.lon),
            a.name
        )),
        _ => None,
    };
    let mut rows = vec![
        (
            "Magnitude",
            format!("{} {}", esc(&mag), esc(q.mag_type.as_deref().unwrap_or(""))),
        ),
        ("Where", esc(q.place.as_deref().unwrap_or("Unknown place"))),
        ("Depth", format!("{} km", num(q.depth_km, 1))),
        ("Time (UTC)", esc(&time.replace('T', " ").replace('Z', ""))),
    ];
    if let Some(a) = &away {
        rows.push(("Distance", esc(a)));
    }
    if q.tsunami {
        rows.push((
            "Tsunami",
            "Possible: check tsunami.gov and local authorities".into(),
        ));
    }
    if let Some(f) = q.felt {
        rows.push(("Felt reports", f.to_string()));
    }
    if let Some(a) = &alert {
        rows.push(("PAGER alert", esc(a)));
    }
    rows.push(("Status", esc(q.status.as_deref().unwrap_or("automatic"))));
    let mut html = String::new();
    if let Some(m) = map {
        html.push_str(&format!(
            "<p><img src=\"{}\" alt=\"USGS ShakeMap intensity map\"></p>",
            esc(m)
        ));
    }
    html.push_str(&facts(&rows));
    html.push_str(&format!("<p>{}</p>", link(&q.url, "Details at the USGS")));
    let mut title = q.title.clone();
    if q.tsunami {
        title.push_str(" (tsunami possible)");
    }
    EventItem {
        guid: format!("quake:{}", q.id),
        item_type: "earthquake".into(),
        title,
        html,
        url: q.url.clone(),
        data: json!({
            "id": q.id,
            "mag": q.mag,
            "mag_type": q.mag_type,
            "place": q.place,
            "time": time,
            "updated": Utc.timestamp_millis_opt(q.updated).single().map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
            "lat": q.lat,
            "lon": q.lon,
            "depth_km": (q.depth_km * 10.0).round() / 10.0,
            "tsunami": q.tsunami,
            "felt": q.felt,
            "cdi": q.cdi,
            "mmi": q.mmi,
            "alert": q.alert,
            "sig": q.sig,
            "status": q.status,
            "url": q.url,
            "distance_km": distance.map(|d| d.round()),
            "away": away,
            "map_image": map,
            "revised": revised,
        }),
        published: q.time,
        notable,
    }
}

/// The ShakeMap intensity image in a quake's detail GeoJSON.
pub fn shakemap_image(detail: &Value) -> Option<String> {
    let maps = detail
        .pointer("/properties/products/shakemap")?
        .as_array()?;
    let contents = maps.first()?.get("contents")?;
    ["download/intensity.jpg", "download/intensity.png"]
        .iter()
        .find_map(|k| {
            contents
                .pointer(&format!("/{}", k.replace('/', "~1")))?
                .get("url")?
                .as_str()
        })
        .filter(|u| u.starts_with("https://"))
        .map(str::to_owned)
}

/// Which quakes to post or update (no network: tested directly). Returns
/// (quake, distance, revised, notable) in posting order.
pub fn plan(state: &QuakeState, selected: &[(Quake, Option<f64>)]) -> Vec<(usize, bool, bool)> {
    let mut out = Vec::new();
    if !state.started {
        for i in 0..selected.len().min(FIRST_POSTS) {
            out.push((i, false, false));
        }
        return out;
    }
    for (i, (q, _)) in selected.iter().enumerate() {
        match state.posted.get(&q.id) {
            None => out.push((i, false, false)),
            Some(p) if p.updated != q.updated => out.push((i, true, revision_matters(p, q))),
            Some(_) => {}
        }
        if out.len() >= MAX_POSTS {
            break;
        }
    }
    out
}

pub async fn refresh(c: &QuakesConfig, ctx: &Context<'_>) -> Result<Refresh, EventError> {
    let mut state: QuakeState = crate::state_of(ctx);
    let json: Value = http::get_json(ctx.http, &feed_url(c), "feed").await?;
    let selected = select(c, parse_feed(&json));
    let mut items = Vec::new();
    let mut details = 0;
    for (i, revised, notable) in plan(&state, &selected) {
        let (q, distance) = &selected[i];
        let known = state.posted.get(&q.id).and_then(|p| p.map.clone());
        let mut map = known;
        let strong = q.mag.unwrap_or(0.0) >= 4.5 || q.alert.is_some();
        if map.is_none()
            && strong
            && details < MAX_DETAILS
            && let Some(d) = &q.detail
            && d.starts_with("https://earthquake.usgs.gov/")
        {
            details += 1;
            if let Ok(detail) = http::get_json::<Value>(ctx.http, d, "quake").await {
                map = shakemap_image(&detail);
            }
        }
        items.push(item(c, q, *distance, map.as_deref(), revised, notable));
        state.posted.insert(
            q.id.clone(),
            Posted {
                updated: q.updated,
                mag: q.mag,
                alert: q.alert.clone(),
                tsunami: q.tsunami,
                time: q.time.timestamp_millis(),
                map,
            },
        );
    }
    // Everything listed now counts as seen (a first check posts only the newest).
    for (q, _) in &selected {
        state.posted.entry(q.id.clone()).or_insert_with(|| Posted {
            updated: q.updated,
            mag: q.mag,
            alert: q.alert.clone(),
            tsunami: q.tsunami,
            time: q.time.timestamp_millis(),
            map: None,
        });
    }
    state.started = true;
    // Forget quakes older than the feeds reach (two weeks).
    let cutoff = (ctx.now - chrono::Duration::days(14)).timestamp_millis();
    state.posted.retain(|_, p| p.time >= cutoff);
    Ok(Refresh {
        items,
        state: serde_json::to_value(state).unwrap_or_default(),
        next_check: crate::next_check(ctx.now, c.interval_minutes),
        title: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distance_and_direction() {
        // Los Angeles to San Francisco: about 559 km.
        let d = distance_km(34.05, -118.24, 37.77, -122.42);
        assert!((d - 559.0).abs() < 5.0, "{d}");
        assert_eq!(compass(34.05, -118.24, 37.77, -122.42), "NW");
    }
}
