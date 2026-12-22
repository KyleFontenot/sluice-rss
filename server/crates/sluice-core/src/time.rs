//! Timestamps. Everything is stored as UTC text in one fixed format,
//! `2026-12-21T18:00:00.000Z`, so string order equals time order in SQL.

use chrono::{DateTime, SecondsFormat, Utc};

pub type Timestamp = DateTime<Utc>;

pub fn now() -> Timestamp {
    Utc::now()
}

/// Formats a timestamp the way the database stores it.
pub fn format(ts: Timestamp) -> String {
    ts.to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// Parses a stored timestamp, or any RFC 3339 timestamp.
pub fn parse(text: &str) -> Option<Timestamp> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

/// `now` in the stored format.
pub fn now_string() -> String {
    format(now())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_ordering() {
        let a = parse("2026-12-21T18:00:00.000Z").unwrap();
        assert_eq!(format(a), "2026-12-21T18:00:00.000Z");
        let b = parse("2026-12-21T12:30:00-08:00").unwrap();
        assert_eq!(format(b), "2026-12-21T20:30:00.000Z");
        assert!(format(a) < format(b));
    }
}
