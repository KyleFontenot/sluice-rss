//! Scores for followed teams from TheSportsDB's v1 API.
//!
//! TheSportsDB's free key (`123`) is meant for development and testing, at
//! 30 requests a minute; its results are limited (each team's last and next
//! game) and live scores are premium-only, so results appear once a game
//! is over. A user with their own (premium) key can set it in Settings >
//! Integrations. Team badges and artwork aren't shown (their licences
//! vary). ESPN's site APIs are unofficial, so they aren't used.

use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::html::{esc, link};
use crate::http::{get_text, parse_json};
use crate::{CardError, CardItem, Context, Keys, Refresh, ScoresConfig};

const FREE_KEY: &str = "123";
pub const ATTRIBUTION: &str = "Data from TheSportsDB";
pub const ATTRIBUTION_URL: &str = "https://www.thesportsdb.com/";

fn key(keys: &Keys) -> &str {
    keys.thesportsdb.as_deref().unwrap_or(FREE_KEY)
}

#[derive(Debug, Deserialize)]
struct TeamsAnswer {
    teams: Option<Vec<TeamRow>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TeamRow {
    id_team: String,
    str_team: String,
    str_league: Option<String>,
    str_sport: Option<String>,
    str_location: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TeamHit {
    pub team_id: String,
    pub name: String,
    pub league: String,
    pub sport: Option<String>,
    pub location: Option<String>,
}

pub fn parse_teams(body: &str) -> Result<Vec<TeamHit>, CardError> {
    let a: TeamsAnswer = parse_json(body, "www.thesportsdb.com")?;
    Ok(a.teams
        .unwrap_or_default()
        .into_iter()
        .map(|t| TeamHit {
            team_id: t.id_team,
            name: t.str_team,
            league: t.str_league.unwrap_or_default(),
            sport: t.str_sport,
            location: t.str_location,
        })
        .collect())
}

pub async fn search_teams(
    http: &reqwest::Client,
    keys: &Keys,
    query: &str,
) -> Result<Vec<TeamHit>, CardError> {
    let q = query.trim();
    if q.len() < 2 || q.len() > 80 {
        return Err(CardError::invalid(
            "type at least two letters of a team name",
        ));
    }
    let mut url = url::Url::parse(&format!(
        "https://www.thesportsdb.com/api/v1/json/{}/searchteams.php",
        key(keys)
    ))
    .map_err(|e| CardError::source(e.to_string()))?;
    url.query_pairs_mut().append_pair("t", q);
    let body = get_text(http, url.as_str(), "application/json").await?;
    parse_teams(&body)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventRow {
    pub id_event: String,
    pub str_event: Option<String>,
    pub str_timestamp: Option<String>,
    pub date_event: Option<String>,
    pub str_time: Option<String>,
    pub str_home_team: Option<String>,
    pub str_away_team: Option<String>,
    pub id_home_team: Option<String>,
    pub id_away_team: Option<String>,
    pub int_home_score: Option<String>,
    pub int_away_score: Option<String>,
    pub str_status: Option<String>,
    pub str_league: Option<String>,
    pub str_venue: Option<String>,
}

#[derive(Debug, Deserialize)]
struct EventsAnswer {
    events: Option<Vec<EventRow>>,
    results: Option<Vec<EventRow>>,
}

pub fn parse_events(body: &str) -> Result<Vec<EventRow>, CardError> {
    let a: EventsAnswer = parse_json(body, "www.thesportsdb.com")?;
    Ok(a.events.or(a.results).unwrap_or_default())
}

impl EventRow {
    /// The start time (TheSportsDB's timestamps are UTC).
    pub fn start(&self) -> Option<DateTime<Utc>> {
        if let Some(ts) = &self.str_timestamp
            && let Ok(t) =
                NaiveDateTime::parse_from_str(ts.trim_end_matches("+00:00"), "%Y-%m-%dT%H:%M:%S")
        {
            return Some(t.and_utc());
        }
        let date = NaiveDate::parse_from_str(self.date_event.as_deref()?, "%Y-%m-%d").ok()?;
        let time = self
            .str_time
            .as_deref()
            .and_then(|t| {
                chrono::NaiveTime::parse_from_str(t.get(..8).unwrap_or(t), "%H:%M:%S").ok()
            })
            .unwrap_or_default();
        Some(date.and_time(time).and_utc())
    }

    fn score(v: &Option<String>) -> Option<i64> {
        v.as_deref().and_then(|s| s.trim().parse().ok())
    }

    fn finished(&self) -> bool {
        let s = self.str_status.as_deref().unwrap_or("").to_lowercase();
        Self::score(&self.int_home_score).is_some()
            && (s.is_empty()
                || s.contains("finish")
                || s == "ft"
                || s == "aet"
                || s == "aot"
                || s.contains("final"))
    }

    /// The game as the card shows it, from `team_id`'s side.
    pub fn json(&self, team_id: &str, team_name: &str, tz: Tz) -> Value {
        let home = Self::score(&self.int_home_score);
        let away = Self::score(&self.int_away_score);
        let is_home = self.id_home_team.as_deref() == Some(team_id);
        let result = match (home, away, self.finished()) {
            (Some(h), Some(a), true) => {
                let (us, them) = if is_home { (h, a) } else { (a, h) };
                Some(match us.cmp(&them) {
                    std::cmp::Ordering::Greater => "W",
                    std::cmp::Ordering::Less => "L",
                    std::cmp::Ordering::Equal => "T",
                })
            }
            _ => None,
        };
        let start = self.start();
        json!({
            "id": self.id_event,
            "team_id": team_id,
            "team": team_name,
            "league": self.str_league,
            "event": self.str_event,
            "home": self.str_home_team,
            "away": self.str_away_team,
            "home_score": home,
            "away_score": away,
            "is_home": is_home,
            "status": self.str_status,
            "finished": self.finished(),
            "result": result,
            "start": start.map(|t| t.to_rfc3339()),
            "local_start": start.map(|t| t.with_timezone(&tz).format("%Y-%m-%dT%H:%M").to_string()),
            "venue": self.str_venue,
        })
    }
}

async fn team_events(
    http: &reqwest::Client,
    keys: &Keys,
    team_id: &str,
) -> Result<(Vec<EventRow>, Vec<EventRow>), CardError> {
    let base = format!("https://www.thesportsdb.com/api/v1/json/{}", key(keys));
    let last = get_text(
        http,
        &format!("{base}/eventslast.php?id={team_id}"),
        "application/json",
    )
    .await?;
    let next = get_text(
        http,
        &format!("{base}/eventsnext.php?id={team_id}"),
        "application/json",
    )
    .await?;
    Ok((parse_events(&last)?, parse_events(&next)?))
}

pub fn card_html(data: &Value, updated: &str) -> String {
    let line = |g: &Value| {
        let score = match (g["home_score"].as_i64(), g["away_score"].as_i64()) {
            (Some(h), Some(a)) => format!(" {h}–{a}"),
            _ => String::new(),
        };
        let when = g["local_start"]
            .as_str()
            .map(crate::html::clock)
            .unwrap_or_default();
        format!(
            "<li><strong>{}</strong> vs <strong>{}</strong>{}{}{}</li>",
            esc(g["home"].as_str().unwrap_or("")),
            esc(g["away"].as_str().unwrap_or("")),
            esc(&score),
            if g["finished"] == true {
                " (final)".to_owned()
            } else {
                format!(", {}", esc(&when))
            },
            g["result"]
                .as_str()
                .map(|r| format!(" <em>{}</em>", esc(r)))
                .unwrap_or_default(),
        )
    };
    let mut out = String::new();
    let today: Vec<String> = data["today"]
        .as_array()
        .into_iter()
        .flatten()
        .map(line)
        .collect();
    if today.is_empty() {
        out.push_str("<p>No games today.</p>");
    } else {
        out.push_str(&format!("<h3>Today</h3><ul>{}</ul>", today.concat()));
    }
    let recent: Vec<String> = data["recent"]
        .as_array()
        .into_iter()
        .flatten()
        .map(line)
        .collect();
    if !recent.is_empty() {
        out.push_str(&format!(
            "<h3>Latest results</h3><ul>{}</ul>",
            recent.concat()
        ));
    }
    let next: Vec<String> = data["upcoming"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|g| {
            let date = g["local_start"].as_str().unwrap_or("");
            format!(
                "<li>{} {}: {}</li>",
                esc(date.get(..10).unwrap_or("")),
                esc(&crate::html::clock(date)),
                esc(g["event"].as_str().unwrap_or(""))
            )
        })
        .collect();
    if !next.is_empty() {
        out.push_str(&format!("<h3>Next up</h3><ul>{}</ul>", next.concat()));
    }
    out.push_str(&format!(
        "<p><small>Updated {}. {}. Results appear after the game.</small></p>",
        esc(updated),
        link(ATTRIBUTION_URL, ATTRIBUTION)
    ));
    out
}

pub async fn refresh(c: &ScoresConfig, ctx: &Context<'_>) -> Result<Refresh, CardError> {
    let tz: Tz = c
        .timezone
        .as_deref()
        .and_then(|t| t.parse().ok())
        .unwrap_or(Tz::UTC);
    let today = ctx.now.with_timezone(&tz).date_naive();
    let mut todays = Vec::new();
    let mut recent = Vec::new();
    let mut upcoming = Vec::new();
    let mut failures = 0;
    let mut first_error = None;
    let mut live_soon = false;
    let mut seen = std::collections::HashSet::new();
    for team in &c.teams {
        let (last, next) = match team_events(ctx.http, ctx.keys, &team.team_id).await {
            Ok(r) => r,
            Err(e) => {
                failures += 1;
                first_error.get_or_insert(e);
                continue;
            }
        };
        for e in last.iter().chain(next.iter()) {
            if !seen.insert((e.id_event.clone(), team.team_id.clone())) {
                continue;
            }
            let Some(start) = e.start() else { continue };
            let game = e.json(&team.team_id, &team.name, tz);
            let day = start.with_timezone(&tz).date_naive();
            if day == today {
                if !e.finished() && start - Duration::minutes(30) <= ctx.now + Duration::hours(1) {
                    live_soon = true;
                }
                todays.push((start, game));
            } else if start < ctx.now && e.finished() {
                if ctx.now - start <= Duration::days(7) {
                    recent.push((start, game));
                }
            } else if start > ctx.now {
                upcoming.push((start, game));
            }
        }
    }
    if failures == c.teams.len()
        && let Some(e) = first_error
    {
        return Err(e);
    }
    todays.sort_by_key(|g| g.0);
    recent.sort_by_key(|g| std::cmp::Reverse(g.0));
    upcoming.sort_by_key(|g| g.0);
    recent.truncate(c.teams.len());
    upcoming.truncate(c.teams.len().max(3));
    let strip = |v: Vec<(DateTime<Utc>, Value)>| v.into_iter().map(|g| g.1).collect::<Vec<_>>();
    let data = json!({
        "date": today.to_string(),
        "timezone": tz.name(),
        "teams": c.teams,
        "today": strip(todays),
        "recent": strip(recent),
        "upcoming": strip(upcoming),
        "attribution": {"text": ATTRIBUTION, "url": ATTRIBUTION_URL},
    });
    let games_today = data["today"].as_array().map_or(0, Vec::len);
    let finals: Vec<String> = data["today"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|g| g["finished"] == true)
        .filter_map(|g| {
            Some(format!(
                "{} {}–{} {}",
                g["home"].as_str()?,
                g["home_score"].as_i64()?,
                g["away_score"].as_i64()?,
                g["away"].as_str()?
            ))
        })
        .collect();
    let title = if !finals.is_empty() {
        format!("Final: {}", finals.join("; "))
    } else if games_today > 0 {
        format!(
            "Game day: {}",
            data["today"][0]["event"].as_str().unwrap_or("today's game")
        )
    } else {
        format!("Scores, {}", today.format("%a %b %-d"))
    };
    let updated = ctx.now.with_timezone(&tz).format("%-I:%M %p").to_string();
    let html = card_html(&data, &updated);
    let start_utc = crate::calendar::IcsTime::Date(today).to_utc(tz);
    let end_utc = crate::calendar::IcsTime::Date(today + Duration::days(1)).to_utc(tz);
    let next = if live_soon {
        ctx.now + Duration::minutes(10)
    } else {
        ctx.now + Duration::hours(1)
    };
    Ok(Refresh {
        items: vec![CardItem {
            guid: format!("scores:{today}"),
            card_type: "scores".into(),
            period: today.to_string(),
            title,
            html,
            url: ATTRIBUTION_URL.into(),
            data,
            expires_at: end_utc,
            published: start_utc,
            notable: false,
        }],
        complete_types: vec!["scores".into()],
        next_check: next.min(end_utc + Duration::minutes(2)),
    })
}
