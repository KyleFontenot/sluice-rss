//! "Your day": today's events (and the next few days', if asked) from a
//! private iCalendar address (Google, Apple and Outlook "secret" ICS links).
//!
//! The address is a secret: it's stored apart from the channel's config,
//! never returned by the API, never logged, and errors only name its host.
//!
//! Parsing uses the `icalendar` crate; recurrences are expanded with the
//! `rrule` crate in the event's own time zone (so a weekly 9:00 meeting
//! stays at 9:00 across daylight saving changes). EXDATEs, RDATEs and
//! moved or cancelled instances (`RECURRENCE-ID`) are honoured; all-day
//! events are dates, not times.

use std::collections::HashSet;

use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, TimeZone, Utc};
use chrono_tz::Tz;
use serde_json::{Value, json};

use crate::html::{clock, esc};
use crate::http::get_text;
use crate::{CalendarConfig, CardError, CardItem, Context, Refresh};

/// A DTSTART/DTEND-style value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum IcsTime {
    Date(NaiveDate),
    Utc(DateTime<Utc>),
    /// Local time in a zone; `None` is "floating" (the reader's zone).
    Local(NaiveDateTime, Option<Tz>),
}

impl IcsTime {
    fn is_date(&self) -> bool {
        matches!(self, Self::Date(_))
    }

    pub fn to_utc(self, fallback: Tz) -> DateTime<Utc> {
        let local = |naive: NaiveDateTime, tz: Tz| {
            tz.from_local_datetime(&naive)
                .earliest()
                .or_else(|| {
                    tz.from_local_datetime(&(naive + Duration::hours(1)))
                        .earliest()
                })
                .map_or_else(|| naive.and_utc(), |t| t.with_timezone(&Utc))
        };
        match self {
            Self::Date(d) => local(d.and_hms_opt(0, 0, 0).unwrap_or_default(), fallback),
            Self::Utc(t) => t,
            Self::Local(n, tz) => local(n, tz.unwrap_or(fallback)),
        }
    }

    fn date(self, tz: Tz) -> NaiveDate {
        match self {
            Self::Date(d) => d,
            other => other.to_utc(tz).with_timezone(&tz).date_naive(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct RawEvent {
    pub uid: String,
    pub summary: String,
    pub location: Option<String>,
    pub start: Option<IcsTime>,
    pub end: Option<IcsTime>,
    pub duration: Option<Duration>,
    pub rrules: Vec<String>,
    pub rdates: Vec<IcsTime>,
    pub exdates: Vec<IcsTime>,
    pub recurrence_id: Option<IcsTime>,
    pub cancelled: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Calendar {
    pub name: Option<String>,
    pub timezone: Option<Tz>,
    pub events: Vec<RawEvent>,
}

/// Windows zone names some Outlook calendars use.
const WINDOWS_ZONES: [(&str, &str); 14] = [
    ("Eastern Standard Time", "America/New_York"),
    ("Central Standard Time", "America/Chicago"),
    ("Mountain Standard Time", "America/Denver"),
    ("US Mountain Standard Time", "America/Phoenix"),
    ("Pacific Standard Time", "America/Los_Angeles"),
    ("Alaskan Standard Time", "America/Anchorage"),
    ("Hawaiian Standard Time", "Pacific/Honolulu"),
    ("GMT Standard Time", "Europe/London"),
    ("W. Europe Standard Time", "Europe/Berlin"),
    ("Romance Standard Time", "Europe/Paris"),
    ("Central Europe Standard Time", "Europe/Budapest"),
    ("Tokyo Standard Time", "Asia/Tokyo"),
    ("India Standard Time", "Asia/Kolkata"),
    ("AUS Eastern Standard Time", "Australia/Sydney"),
];

/// An IANA zone from a TZID: plain names, quoted ones, prefixed ones
/// (`/mozilla.org/20050126_1/America/New_York`) and Windows names.
pub fn parse_tzid(tzid: &str) -> Option<Tz> {
    let tzid = tzid.trim().trim_matches('"');
    if let Ok(tz) = tzid.parse::<Tz>() {
        return Some(tz);
    }
    if let Some((_, iana)) = WINDOWS_ZONES.iter().find(|(w, _)| *w == tzid) {
        return iana.parse().ok();
    }
    let parts: Vec<&str> = tzid.split('/').collect();
    (1..parts.len()).find_map(|i| parts[i..].join("/").parse().ok())
}

fn parse_value(value: &str, tzid: Option<&str>, is_date: bool) -> Option<IcsTime> {
    let v = value.trim();
    if is_date || v.len() == 8 {
        return NaiveDate::parse_from_str(v, "%Y%m%d")
            .ok()
            .map(IcsTime::Date);
    }
    if let Some(utc) = v.strip_suffix('Z') {
        return NaiveDateTime::parse_from_str(utc, "%Y%m%dT%H%M%S")
            .ok()
            .map(|n| IcsTime::Utc(n.and_utc()));
    }
    let naive = NaiveDateTime::parse_from_str(v, "%Y%m%dT%H%M%S").ok()?;
    Some(IcsTime::Local(naive, tzid.and_then(parse_tzid)))
}

fn prop_time(p: &icalendar::parser::Property<'_>) -> Vec<IcsTime> {
    let mut tzid = None;
    let mut is_date = false;
    for param in &p.params {
        let key = param.key.as_str();
        let val = param.val.as_ref().map(|v| v.as_str());
        if key.eq_ignore_ascii_case("TZID") {
            tzid = val;
        } else if key.eq_ignore_ascii_case("VALUE")
            && val.is_some_and(|v| v.eq_ignore_ascii_case("DATE"))
        {
            is_date = true;
        }
    }
    p.val
        .as_str()
        .split(',')
        .filter_map(|v| parse_value(v, tzid, is_date))
        .collect()
}

/// An ISO 8601 duration (`PT1H30M`, `P1D`, `-PT15M`).
pub fn parse_duration(s: &str) -> Option<Duration> {
    let s = s.trim();
    let (neg, s) = match s.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    let s = s.strip_prefix('P')?;
    let mut total = Duration::zero();
    let mut number = String::new();
    let mut in_time = false;
    for c in s.chars() {
        match c {
            'T' => in_time = true,
            '0'..='9' => number.push(c),
            unit => {
                let n: i64 = number.parse().ok()?;
                number.clear();
                total += match (unit, in_time) {
                    ('W', _) => Duration::weeks(n),
                    ('D', _) => Duration::days(n),
                    ('H', true) => Duration::hours(n),
                    ('M', true) => Duration::minutes(n),
                    ('S', true) => Duration::seconds(n),
                    _ => return None,
                };
            }
        }
    }
    Some(if neg { -total } else { total })
}

fn text(p: &icalendar::parser::Property<'_>) -> String {
    p.val
        .as_str()
        .replace("\\n", " ")
        .replace("\\N", " ")
        .replace("\\,", ",")
        .replace("\\;", ";")
        .replace("\\\\", "\\")
        .trim()
        .to_owned()
}

/// Parses an iCalendar document.
pub fn parse(ics: &str) -> Result<Calendar, CardError> {
    if !ics.trim_start().starts_with("BEGIN:VCALENDAR") {
        return Err(CardError::source(
            "that address didn't return a calendar (ICS)",
        ));
    }
    let unfolded = icalendar::parser::unfold(ics);
    let cal = icalendar::parser::read_calendar(&unfolded)
        .map_err(|_| CardError::source("the calendar (ICS) couldn't be read"))?;
    let mut out = Calendar::default();
    for p in &cal.properties {
        match p.name.as_str() {
            "X-WR-CALNAME" => out.name = Some(text(p)).filter(|n| !n.is_empty()),
            "X-WR-TIMEZONE" => out.timezone = parse_tzid(p.val.as_str()),
            _ => {}
        }
    }
    for c in cal.components.iter().filter(|c| c.name == "VEVENT") {
        let mut e = RawEvent::default();
        for p in &c.properties {
            match p.name.as_str() {
                "UID" => e.uid = p.val.as_str().to_owned(),
                "SUMMARY" => e.summary = text(p),
                "LOCATION" => e.location = Some(text(p)).filter(|l| !l.is_empty()),
                "DTSTART" => e.start = prop_time(p).into_iter().next(),
                "DTEND" => e.end = prop_time(p).into_iter().next(),
                "DURATION" => e.duration = parse_duration(p.val.as_str()),
                "RRULE" => e.rrules.push(p.val.as_str().to_owned()),
                "RDATE" => e.rdates.extend(prop_time(p)),
                "EXDATE" => e.exdates.extend(prop_time(p)),
                "RECURRENCE-ID" => e.recurrence_id = prop_time(p).into_iter().next(),
                "STATUS" => e.cancelled = p.val.as_str().eq_ignore_ascii_case("CANCELLED"),
                _ => {}
            }
        }
        if e.start.is_some() {
            out.events.push(e);
        }
    }
    Ok(out)
}

/// One occurrence within the window.
#[derive(Debug, Clone, PartialEq)]
pub struct Occurrence {
    pub title: String,
    pub location: Option<String>,
    pub all_day: bool,
    /// All-day: midnight of the first day in the reader's zone.
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    /// All-day: the first and last (inclusive) day.
    pub first_day: NaiveDate,
    pub last_day: NaiveDate,
}

/// The RRULE as the `rrule` crate wants it: an UNTIL given as a date or a
/// local time becomes UTC (RFC 5545 says it must be when DTSTART has a zone).
fn normalise_rrule(rule: &str) -> String {
    rule.split(';')
        .map(|part| match part.split_once('=') {
            Some((k, v)) if k.eq_ignore_ascii_case("UNTIL") => {
                let v = v.trim();
                if v.len() == 8 {
                    format!("UNTIL={v}T235959Z")
                } else if !v.ends_with('Z') {
                    format!("UNTIL={v}Z")
                } else {
                    format!("UNTIL={v}")
                }
            }
            _ => part.to_owned(),
        })
        .collect::<Vec<_>>()
        .join(";")
}

/// Start times of a recurring event's instances up to `before`.
fn expand(
    e: &RawEvent,
    start: IcsTime,
    tz: Tz,
    after: DateTime<Utc>,
    before: DateTime<Utc>,
) -> Vec<DateTime<Utc>> {
    let (dtstart, zone) = match start {
        IcsTime::Utc(t) => (format!("DTSTART:{}", t.format("%Y%m%dT%H%M%SZ")), Tz::UTC),
        IcsTime::Local(n, z) => {
            let z = z.unwrap_or(tz);
            (
                format!("DTSTART;TZID={}:{}", z.name(), n.format("%Y%m%dT%H%M%S")),
                z,
            )
        }
        IcsTime::Date(d) => (
            format!("DTSTART;TZID={}:{}T000000", tz.name(), d.format("%Y%m%d")),
            tz,
        ),
    };
    let mut out = Vec::new();
    for rule in &e.rrules {
        let text = format!("{dtstart}\nRRULE:{}", normalise_rrule(rule));
        let Ok(set) = text.parse::<rrule::RRuleSet>() else {
            continue;
        };
        let after = rrule::Tz::Tz(zone).from_utc_datetime(&after.naive_utc());
        let before = rrule::Tz::Tz(zone).from_utc_datetime(&before.naive_utc());
        let result = set.after(after).before(before).all(1000);
        out.extend(result.dates.into_iter().map(|d| d.with_timezone(&Utc)));
    }
    out
}

/// Occurrences overlapping `[from_day, from_day + days)` in zone `tz`.
pub fn occurrences(cal: &Calendar, tz: Tz, from_day: NaiveDate, days: u32) -> Vec<Occurrence> {
    let to_day = from_day + Duration::days(i64::from(days));
    let from = IcsTime::Date(from_day).to_utc(tz);
    let to = IcsTime::Date(to_day).to_utc(tz);
    // Instances moved or cancelled by a RECURRENCE-ID override.
    let overridden: HashSet<(String, DateTime<Utc>)> = cal
        .events
        .iter()
        .filter_map(|e| Some((e.uid.clone(), e.recurrence_id?.to_utc(tz))))
        .collect();
    let mut out = Vec::new();
    for e in &cal.events {
        if e.cancelled {
            continue;
        }
        let Some(start) = e.start else { continue };
        let all_day = start.is_date();
        let duration = match (e.end, e.duration) {
            (Some(end), _) => end.to_utc(tz) - start.to_utc(tz),
            (None, Some(d)) => d,
            (None, None) if all_day => Duration::days(1),
            (None, None) => Duration::zero(),
        }
        .max(Duration::zero());
        let first = start.to_utc(tz);
        let mut starts: Vec<DateTime<Utc>> = if e.rrules.is_empty() || e.recurrence_id.is_some() {
            vec![first]
        } else {
            // Instances that began before the window but still run into it.
            let mut s = expand(e, start, tz, from - duration - Duration::days(1), to);
            if s.is_empty() && first < to {
                // A rule the crate couldn't read: at least the first one.
                s.push(first);
            }
            s
        };
        for rdate in &e.rdates {
            starts.push(rdate.to_utc(tz));
        }
        let excluded: Vec<DateTime<Utc>> = e.exdates.iter().map(|x| x.to_utc(tz)).collect();
        let excluded_days: Vec<NaiveDate> = e.exdates.iter().map(|x| x.date(tz)).collect();
        starts.sort();
        starts.dedup();
        for s in starts {
            if excluded.contains(&s)
                || (all_day && excluded_days.contains(&s.with_timezone(&tz).date_naive()))
            {
                continue;
            }
            if e.recurrence_id.is_none()
                && !e.rrules.is_empty()
                && overridden.contains(&(e.uid.clone(), s))
            {
                continue;
            }
            let end = s + duration;
            let overlaps = if duration.is_zero() {
                s >= from && s < to
            } else {
                s < to && end > from
            };
            if !overlaps {
                continue;
            }
            let first_day = s.with_timezone(&tz).date_naive();
            let last_day = if duration.is_zero() {
                first_day
            } else {
                (end - Duration::seconds(1)).with_timezone(&tz).date_naive()
            };
            out.push(Occurrence {
                title: if e.summary.is_empty() {
                    "Busy".to_owned()
                } else {
                    e.summary.clone()
                },
                location: e.location.clone(),
                all_day,
                start: s,
                end,
                first_day,
                last_day,
            });
        }
    }
    out.sort_by(|a, b| (!a.all_day, a.start, &a.title).cmp(&(!b.all_day, b.start, &b.title)));
    out
}

/// The card's data: the events of each day of the window.
pub fn card_data(cal: &Calendar, tz: Tz, today: NaiveDate, days: u32) -> Value {
    let events = occurrences(cal, tz, today, days);
    let fmt = |t: DateTime<Utc>| t.with_timezone(&tz).format("%Y-%m-%dT%H:%M").to_string();
    let days_json: Vec<Value> = (0..days)
        .map(|i| {
            let day = today + Duration::days(i64::from(i));
            let list: Vec<Value> = events
                .iter()
                .filter(|o| o.first_day <= day && o.last_day >= day)
                .map(|o| {
                    json!({
                        "title": o.title,
                        "location": o.location,
                        "all_day": o.all_day,
                        "start": if o.all_day { json!(o.first_day.to_string()) } else { json!(fmt(o.start)) },
                        "end": if o.all_day { json!(o.last_day.to_string()) } else { json!(fmt(o.end)) },
                        "continues": o.first_day < day,
                        "continues_after": o.last_day > day,
                    })
                })
                .collect();
            json!({"date": day.to_string(), "events": list})
        })
        .collect();
    json!({
        "date": today.to_string(),
        "timezone": tz.name(),
        "calendar": cal.name,
        "days": days_json,
    })
}

pub fn card_html(data: &Value, updated: &str) -> String {
    let mut out = String::new();
    for day in data["days"].as_array().into_iter().flatten() {
        let date = day["date"].as_str().unwrap_or("");
        let heading = NaiveDate::parse_from_str(date, "%Y-%m-%d")
            .map(|d| d.format("%A, %B %-d").to_string())
            .unwrap_or_default();
        out.push_str(&format!("<h3>{}</h3>", esc(&heading)));
        let events = day["events"].as_array().cloned().unwrap_or_default();
        if events.is_empty() {
            out.push_str("<p>Nothing scheduled.</p>");
            continue;
        }
        out.push_str("<ul>");
        for e in events {
            let when = if e["all_day"] == true {
                "All day".to_owned()
            } else if e["continues"] == true {
                format!("until {}", clock(e["end"].as_str().unwrap_or("")))
            } else {
                clock(e["start"].as_str().unwrap_or(""))
            };
            out.push_str(&format!(
                "<li><strong>{}</strong> {}",
                esc(&when),
                esc(e["title"].as_str().unwrap_or(""))
            ));
            if let Some(l) = e["location"].as_str() {
                out.push_str(&format!(" <small>({})</small>", esc(l)));
            }
            out.push_str("</li>");
        }
        out.push_str("</ul>");
    }
    out.push_str(&format!("<p><small>Updated {}.</small></p>", esc(updated)));
    out
}

/// `webcal://` addresses are https.
pub fn fetch_address(url: &str) -> Result<String, CardError> {
    let url = url.trim();
    let url = match url.strip_prefix("webcal://") {
        Some(rest) => format!("https://{rest}"),
        None => url.to_owned(),
    };
    let parsed =
        url::Url::parse(&url).map_err(|_| CardError::invalid("that isn't a calendar address"))?;
    if !matches!(parsed.scheme(), "https" | "http") || parsed.host_str().is_none() {
        return Err(CardError::invalid(
            "a calendar address starts with https:// or webcal://",
        ));
    }
    Ok(url)
}

pub async fn fetch(http: &reqwest::Client, secret: &str) -> Result<Calendar, CardError> {
    let url = fetch_address(secret)?;
    let body = get_text(http, &url, "text/calendar, */*").await?;
    parse(&body)
}

pub fn timezone_of(c: &CalendarConfig, cal: &Calendar) -> Tz {
    c.timezone
        .as_deref()
        .and_then(parse_tzid)
        .or(cal.timezone)
        .unwrap_or(Tz::UTC)
}

pub async fn refresh(c: &CalendarConfig, ctx: &Context<'_>) -> Result<Refresh, CardError> {
    let secret = ctx.secret.ok_or_else(|| {
        CardError::invalid("this calendar has no address; set one in its settings")
    })?;
    let cal = fetch(ctx.http, secret).await?;
    let tz = timezone_of(c, &cal);
    let local_now = ctx.now.with_timezone(&tz);
    let today = local_now.date_naive();
    let day_start = IcsTime::Date(today).to_utc(tz);
    let day_end = IcsTime::Date(today + Duration::days(1)).to_utc(tz);
    let post_at = IcsTime::Local(
        today
            .and_hms_opt(u32::from(c.hour), 0, 0)
            .unwrap_or_default(),
        Some(tz),
    )
    .to_utc(tz);
    let tomorrow_post = IcsTime::Local(
        (today + Duration::days(1))
            .and_hms_opt(u32::from(c.hour), 0, 0)
            .unwrap_or_default(),
        Some(tz),
    )
    .to_utc(tz);
    if ctx.now < post_at {
        // Too early for today's card.
        return Ok(Refresh {
            items: Vec::new(),
            complete_types: Vec::new(),
            next_check: post_at + Duration::seconds(30),
        });
    }
    let data = card_data(&cal, tz, today, u32::from(c.days_ahead));
    let count = data["days"][0]["events"].as_array().map_or(0, Vec::len);
    let title = match count {
        0 => format!("Your day, {}: nothing scheduled", today.format("%A %b %-d")),
        1 => format!("Your day, {}: 1 event", today.format("%A %b %-d")),
        n => format!("Your day, {}: {n} events", today.format("%A %b %-d")),
    };
    let updated = local_now.format("%-I:%M %p").to_string();
    let html = card_html(&data, &updated);
    Ok(Refresh {
        items: vec![CardItem {
            guid: format!("calendar:{today}"),
            card_type: "calendar".into(),
            period: today.to_string(),
            title,
            html,
            url: String::new(),
            data,
            expires_at: day_end,
            published: post_at.max(day_start),
            notable: false,
        }],
        complete_types: vec!["calendar".into()],
        next_check: (ctx.now + Duration::hours(1)).min(tomorrow_post + Duration::seconds(30)),
    })
}
