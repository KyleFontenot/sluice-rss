//! US equity market hours (NYSE/Nasdaq): regular session 9:30 to 16:00
//! New York time (13:00 on early-close days), pre-market from 4:00, after
//! hours to 20:00; closed on weekends and NYSE holidays. Holidays follow
//! NYSE's rules: New Year's Day, Martin Luther King Jr. Day, Washington's
//! Birthday, Good Friday, Memorial Day, Juneteenth (from 2022),
//! Independence Day, Labor Day, Thanksgiving and Christmas; a Saturday
//! holiday is observed on the Friday before (except New Year's Day, which
//! then isn't observed), a Sunday one on the Monday after. Early closes: the
//! day before Independence Day, the day after Thanksgiving and Christmas
//! Eve (when they are trading days). Unscheduled closures aren't known.

use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveTime, TimeZone, Utc, Weekday};
use chrono_tz::America::New_York;
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Session {
    /// 4:00 to the open.
    Pre,
    Open,
    /// The close to 20:00.
    After,
    Closed,
}

fn nth_weekday(year: i32, month: u32, weekday: Weekday, n: u8) -> NaiveDate {
    NaiveDate::from_weekday_of_month_opt(year, month, weekday, n).unwrap_or_default()
}

fn last_weekday(year: i32, month: u32, weekday: Weekday) -> NaiveDate {
    let mut d = NaiveDate::from_ymd_opt(year, month + 1, 1)
        .unwrap_or_default()
        .pred_opt()
        .unwrap_or_default();
    while d.weekday() != weekday {
        d = d.pred_opt().unwrap_or_default();
    }
    d
}

/// Easter Sunday (anonymous Gregorian algorithm).
fn easter(year: i32) -> NaiveDate {
    let a = year % 19;
    let b = year / 100;
    let c = year % 100;
    let d = b / 4;
    let e = b % 4;
    let f = (b + 8) / 25;
    let g = (b - f + 1) / 3;
    let h = (19 * a + b - d - g + 15) % 30;
    let i = c / 4;
    let k = c % 4;
    let l = (32 + 2 * e + 2 * i - h - k) % 7;
    let m = (a + 11 * h + 22 * l) / 451;
    let month = (h + l - 7 * m + 114) / 31;
    let day = (h + l - 7 * m + 114) % 31 + 1;
    NaiveDate::from_ymd_opt(year, month as u32, day as u32).unwrap_or_default()
}

fn observed(d: NaiveDate) -> NaiveDate {
    match d.weekday() {
        Weekday::Sat => d.pred_opt().unwrap_or(d),
        Weekday::Sun => d.succ_opt().unwrap_or(d),
        _ => d,
    }
}

/// Whether NYSE is closed all day for a holiday.
pub fn is_holiday(d: NaiveDate) -> bool {
    let y = d.year();
    let ymd = |m, day| NaiveDate::from_ymd_opt(y, m, day).unwrap_or_default();
    let new_year = ymd(1, 1);
    let mut days = vec![
        nth_weekday(y, 1, Weekday::Mon, 3),
        nth_weekday(y, 2, Weekday::Mon, 3),
        easter(y) - Duration::days(2),
        last_weekday(y, 5, Weekday::Mon),
        observed(ymd(7, 4)),
        nth_weekday(y, 9, Weekday::Mon, 1),
        nth_weekday(y, 11, Weekday::Thu, 4),
        observed(ymd(12, 25)),
    ];
    // A Saturday New Year's Day isn't observed on the Friday before.
    if new_year.weekday() != Weekday::Sat {
        days.push(observed(new_year));
    }
    if y >= 2022 {
        days.push(observed(ymd(6, 19)));
    }
    days.contains(&d)
}

pub fn is_trading_day(d: NaiveDate) -> bool {
    !matches!(d.weekday(), Weekday::Sat | Weekday::Sun) && !is_holiday(d)
}

/// Days the market closes at 13:00.
pub fn is_early_close(d: NaiveDate) -> bool {
    if !is_trading_day(d) {
        return false;
    }
    let y = d.year();
    let thanksgiving = nth_weekday(y, 11, Weekday::Thu, 4);
    let july3 = NaiveDate::from_ymd_opt(y, 7, 3).unwrap_or_default();
    let dec24 = NaiveDate::from_ymd_opt(y, 12, 24).unwrap_or_default();
    d == thanksgiving + Duration::days(1) || d == july3 || d == dec24
}

fn ny(d: NaiveDate, h: u32, m: u32) -> DateTime<Utc> {
    let naive = d.and_time(NaiveTime::from_hms_opt(h, m, 0).unwrap_or_default());
    New_York
        .from_local_datetime(&naive)
        .earliest()
        .map(|t| t.with_timezone(&Utc))
        .unwrap_or_else(|| Utc.from_utc_datetime(&naive))
}

/// The regular session's open and close on a trading day.
pub fn session_times(d: NaiveDate) -> (DateTime<Utc>, DateTime<Utc>) {
    let close = if is_early_close(d) { 13 } else { 16 };
    (ny(d, 9, 30), ny(d, close, 0))
}

/// New York's date at `t`.
pub fn ny_date(t: DateTime<Utc>) -> NaiveDate {
    t.with_timezone(&New_York).date_naive()
}

pub fn session(t: DateTime<Utc>) -> Session {
    let d = ny_date(t);
    if !is_trading_day(d) {
        return Session::Closed;
    }
    let (open, close) = session_times(d);
    if t < ny(d, 4, 0) || t >= ny(d, 20, 0) {
        Session::Closed
    } else if t < open {
        Session::Pre
    } else if t < close {
        Session::Open
    } else {
        Session::After
    }
}

/// The trading day a card at `t` belongs to: today from 4:00 on a trading
/// day, else the last trading day before.
pub fn trading_day(t: DateTime<Utc>) -> NaiveDate {
    let mut d = ny_date(t);
    if is_trading_day(d) && t >= ny(d, 4, 0) {
        return d;
    }
    loop {
        d = d.pred_opt().unwrap_or(d);
        if is_trading_day(d) {
            return d;
        }
    }
}

/// The next trading day after `d`.
pub fn next_trading_day(d: NaiveDate) -> NaiveDate {
    let mut d = d.succ_opt().unwrap_or(d);
    while !is_trading_day(d) {
        d = d.succ_opt().unwrap_or(d);
    }
    d
}

/// When the card of trading day `d` stops being current: 4:00 on the
/// next trading day.
pub fn card_expiry(d: NaiveDate) -> DateTime<Utc> {
    ny(next_trading_day(d), 4, 0)
}

/// 4:00 New York time on `d` (pre-market starts).
pub fn premarket_start(d: NaiveDate) -> DateTime<Utc> {
    ny(d, 4, 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }
    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    #[test]
    fn holidays() {
        // NYSE 2026: Jan 1, Jan 19, Feb 16, Apr 3, May 25, Jun 19, Jul 3
        // (observed), Sep 7, Nov 26, Dec 25.
        for (m, d) in [
            (1, 1),
            (1, 19),
            (2, 16),
            (4, 3),
            (5, 25),
            (6, 19),
            (7, 3),
            (9, 7),
            (11, 26),
            (12, 25),
        ] {
            assert!(is_holiday(day(2026, m, d)), "2026-{m}-{d}");
        }
        assert!(!is_holiday(day(2026, 12, 24)));
        // 2022: New Year's Day was a Saturday and not observed on Dec 31, 2021.
        assert!(!is_holiday(day(2021, 12, 31)));
        // 2027: Christmas on a Saturday is observed Friday Dec 24.
        assert!(is_holiday(day(2027, 12, 24)));
        assert!(!is_trading_day(day(2026, 12, 26)));
    }

    #[test]
    fn early_closes() {
        assert!(is_early_close(day(2026, 11, 27)));
        assert!(is_early_close(day(2026, 12, 24)));
        // 2026-07-03 is the observed holiday itself, not an early close.
        assert!(!is_early_close(day(2026, 7, 3)));
        let (_, close) = session_times(day(2026, 12, 24));
        assert_eq!(close, at("2026-12-24T18:00:00Z"));
    }

    #[test]
    fn sessions_across_dst() {
        // Winter: EST (UTC-5).
        assert_eq!(session(at("2026-12-22T14:29:00Z")), Session::Pre);
        assert_eq!(session(at("2026-12-22T14:30:00Z")), Session::Open);
        assert_eq!(session(at("2026-12-22T21:00:00Z")), Session::After);
        assert_eq!(session(at("2026-12-23T01:00:00Z")), Session::Closed);
        // Summer: EDT (UTC-4).
        assert_eq!(session(at("2026-07-06T13:30:00Z")), Session::Open);
        // Saturday.
        assert_eq!(session(at("2026-12-19T15:00:00Z")), Session::Closed);
    }

    #[test]
    fn trading_day_of_a_weekend_is_friday() {
        assert_eq!(trading_day(at("2026-12-19T15:00:00Z")), day(2026, 12, 18));
        // Monday before 4:00 New York time: still Friday's.
        assert_eq!(trading_day(at("2026-12-21T08:00:00Z")), day(2026, 12, 18));
        assert_eq!(trading_day(at("2026-12-21T10:00:00Z")), day(2026, 12, 21));
        // Christmas (Friday) belongs to Thursday the 24th; it expires Monday 4:00.
        assert_eq!(trading_day(at("2026-12-25T15:00:00Z")), day(2026, 12, 24));
        assert_eq!(card_expiry(day(2026, 12, 24)), at("2026-12-28T09:00:00Z"));
    }
}
