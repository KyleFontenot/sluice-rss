//! Sun and moon, computed locally (no API): the sun's elevation from NOAA's
//! solar calculator formulas, rise/set and golden hours as the moments it
//! crosses given elevations, and new/full moons from Meeus, *Astronomical
//! Algorithms*, chapter 49 (good to a few minutes).

// Published constants, written as their sources print them.
#![allow(clippy::inconsistent_digit_grouping)]

use chrono::{DateTime, Duration, Utc};
use serde::Serialize;

fn julian_day(t: DateTime<Utc>) -> f64 {
    t.timestamp() as f64 / 86_400.0 + 2_440_587.5
}

fn from_julian_day(jd: f64) -> DateTime<Utc> {
    let secs = ((jd - 2_440_587.5) * 86_400.0).round() as i64;
    DateTime::from_timestamp(secs, 0).unwrap_or_default()
}

/// The sun's elevation above the horizon in degrees (no refraction).
pub fn sun_elevation(t: DateTime<Utc>, lat: f64, lon: f64) -> f64 {
    let jc = (julian_day(t) - 2_451_545.0) / 36_525.0;
    let l0 = (280.46646 + jc * (36_000.76983 + jc * 0.000_303_2)).rem_euclid(360.0);
    let m = 357.52911 + jc * (35_999.05029 - 0.000_153_7 * jc);
    let e = 0.016_708_634 - jc * (0.000_042_037 + 0.000_000_126_7 * jc);
    let mr = m.to_radians();
    let c = mr.sin() * (1.914_602 - jc * (0.004_817 + 0.000_014 * jc))
        + (2.0 * mr).sin() * (0.019_993 - 0.000_101 * jc)
        + (3.0 * mr).sin() * 0.000_289;
    let true_long = l0 + c;
    let omega = (125.04 - 1934.136 * jc).to_radians();
    let app_long = true_long - 0.005_69 - 0.004_78 * omega.sin();
    let mean_obliq =
        23.0 + (26.0 + (21.448 - jc * (46.815 + jc * (0.000_59 - jc * 0.001_813))) / 60.0) / 60.0;
    let obliq = (mean_obliq + 0.002_56 * omega.cos()).to_radians();
    let decl = (obliq.sin() * app_long.to_radians().sin()).asin();
    let y = (obliq / 2.0).tan().powi(2);
    let l0r = l0.to_radians();
    let eq_time = 4.0
        * (y * (2.0 * l0r).sin() - 2.0 * e * mr.sin() + 4.0 * e * y * mr.sin() * (2.0 * l0r).cos()
            - 0.5 * y * y * (4.0 * l0r).sin()
            - 1.25 * e * e * (2.0 * mr).sin())
        .to_degrees();
    let minutes = (t.timestamp().rem_euclid(86_400)) as f64 / 60.0;
    let tst = (minutes + eq_time + 4.0 * lon).rem_euclid(1440.0);
    let ha = if tst / 4.0 < 0.0 {
        tst / 4.0 + 180.0
    } else {
        tst / 4.0 - 180.0
    };
    let latr = lat.to_radians();
    let cos_zenith = latr.sin() * decl.sin() + latr.cos() * decl.cos() * ha.to_radians().cos();
    90.0 - cos_zenith.clamp(-1.0, 1.0).acos().to_degrees()
}

/// Moments in `[from, to)` when the sun crosses `elevation` degrees:
/// `(time, rising)`.
pub fn sun_crossings(
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    lat: f64,
    lon: f64,
    elevation: f64,
) -> Vec<(DateTime<Utc>, bool)> {
    let f = |t: DateTime<Utc>| sun_elevation(t, lat, lon) - elevation;
    let step = Duration::minutes(10);
    let mut out = Vec::new();
    let mut a = from;
    let mut fa = f(a);
    while a < to {
        let b = (a + step).min(to);
        let fb = f(b);
        if (fa < 0.0) != (fb < 0.0) {
            let (mut lo, mut hi) = (a, b);
            while hi - lo > Duration::seconds(1) {
                let mid = lo + (hi - lo) / 2;
                if (f(mid) < 0.0) == (fa < 0.0) {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            out.push((hi, fa < 0.0));
        }
        a = b;
        fa = fb;
    }
    out
}

/// The sun's day between two instants (a local day's start and end).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SunDay {
    pub sunrise: Option<DateTime<Utc>>,
    pub sunset: Option<DateTime<Utc>>,
    pub solar_noon: DateTime<Utc>,
    /// Civil twilight: the sun 6° below the horizon.
    pub dawn: Option<DateTime<Utc>>,
    pub dusk: Option<DateTime<Utc>>,
    /// Golden hours: the sun between 6° below and 6° above the horizon.
    pub golden_morning: Option<(DateTime<Utc>, DateTime<Utc>)>,
    pub golden_evening: Option<(DateTime<Utc>, DateTime<Utc>)>,
    /// Seconds of daylight (sunrise to sunset; whole day or none at the poles).
    pub daylight_seconds: i64,
    pub max_elevation: f64,
}

/// Sunrise, sunset, twilight and golden hours within `[from, to)`.
pub fn sun_day(from: DateTime<Utc>, to: DateTime<Utc>, lat: f64, lon: f64) -> SunDay {
    let first = |elev: f64, rising: bool| {
        sun_crossings(from, to, lat, lon, elev)
            .into_iter()
            .find(|(_, r)| *r == rising)
            .map(|(t, _)| t)
    };
    // Standard refraction and the sun's radius.
    let sunrise = first(-0.833, true);
    let sunset = first(-0.833, false);
    let dawn = first(-6.0, true);
    let dusk = first(-6.0, false);
    let high_rise = first(6.0, true);
    let high_set = first(6.0, false);
    // Noon: the highest sample, refined.
    let mut best = from;
    let mut best_e = f64::MIN;
    let mut t = from;
    while t < to {
        let e = sun_elevation(t, lat, lon);
        if e > best_e {
            best_e = e;
            best = t;
        }
        t += Duration::minutes(5);
    }
    let (mut lo, mut hi) = (best - Duration::minutes(5), best + Duration::minutes(5));
    while hi - lo > Duration::seconds(2) {
        let m1 = lo + (hi - lo) / 3;
        let m2 = hi - (hi - lo) / 3;
        if sun_elevation(m1, lat, lon) < sun_elevation(m2, lat, lon) {
            lo = m1;
        } else {
            hi = m2;
        }
    }
    let solar_noon = lo + (hi - lo) / 2;
    let max_elevation = sun_elevation(solar_noon, lat, lon);
    let daylight_seconds = match (sunrise, sunset) {
        (Some(r), Some(s)) if s > r => (s - r).num_seconds(),
        (Some(r), None) => (to - r).num_seconds(),
        (None, Some(s)) => (s - from).num_seconds(),
        _ if max_elevation > -0.833 => (to - from).num_seconds(),
        _ => 0,
    };
    let golden_morning = match (dawn.or(sunrise), high_rise) {
        (Some(a), Some(b)) if b > a => Some((a, b)),
        _ => None,
    };
    let golden_evening = match (high_set, dusk.or(sunset)) {
        (Some(a), Some(b)) if b > a => Some((a, b)),
        _ => None,
    };
    SunDay {
        sunrise,
        sunset,
        solar_noon,
        dawn,
        dusk,
        golden_morning,
        golden_evening,
        daylight_seconds,
        max_elevation,
    }
}

/// A true new (`full = false`) or full moon of lunation `k` (Meeus 49).
fn lunar_phase_jde(k: f64, full: bool) -> f64 {
    let k = if full { k.floor() + 0.5 } else { k.floor() };
    let t = k / 1236.85;
    let jde = 2_451_550.097_66 + 29.530_588_861 * k + 0.000_154_37 * t * t
        - 0.000_000_150 * t.powi(3)
        + 0.000_000_000_73 * t.powi(4);
    let e = 1.0 - 0.002_516 * t - 0.000_007_4 * t * t;
    let m =
        (2.5534 + 29.105_356_70 * k - 0.000_001_4 * t * t - 0.000_000_11 * t.powi(3)).to_radians();
    let mp = (201.5643 + 385.816_935_28 * k + 0.010_758_2 * t * t + 0.000_012_38 * t.powi(3)
        - 0.000_000_058 * t.powi(4))
    .to_radians();
    let f = (160.7108 + 390.670_502_84 * k - 0.001_611_8 * t * t - 0.000_002_27 * t.powi(3)
        + 0.000_000_011 * t.powi(4))
    .to_radians();
    let om =
        (124.7746 - 1.563_755_88 * k + 0.002_067_2 * t * t + 0.000_002_15 * t.powi(3)).to_radians();
    let (a, b, c, d) = if full {
        (-0.40614, 0.17302, 0.01614, 0.01043)
    } else {
        (-0.40720, 0.17241, 0.01608, 0.01039)
    };
    let corr = a * mp.sin()
        + b * e * m.sin()
        + c * (2.0 * mp).sin()
        + d * (2.0 * f).sin()
        + if full { 0.00734 } else { 0.00739 } * e * (mp - m).sin()
        - if full { 0.00515 } else { 0.00514 } * e * (mp + m).sin()
        + if full { 0.00209 } else { 0.00208 } * e * e * (2.0 * m).sin()
        - 0.00111 * (mp - 2.0 * f).sin()
        - 0.00057 * (mp + 2.0 * f).sin()
        + 0.00056 * e * (2.0 * mp + m).sin()
        - 0.00042 * (3.0 * mp).sin()
        + 0.00042 * e * (m + 2.0 * f).sin()
        + 0.00038 * e * (m - 2.0 * f).sin()
        - 0.00024 * e * (2.0 * mp - m).sin()
        - 0.00017 * om.sin();
    jde + corr
}

fn lunation_near(t: DateTime<Utc>) -> f64 {
    ((julian_day(t) - 2_451_550.097_66) / 29.530_588_861).floor()
}

/// The first new (or full) moon after `t`.
pub fn next_phase(t: DateTime<Utc>, full: bool) -> DateTime<Utc> {
    let k0 = lunation_near(t);
    (-1..=2)
        .map(|d| from_julian_day(lunar_phase_jde(k0 + f64::from(d), full)))
        .find(|m| *m > t)
        .unwrap_or(t)
}

/// The last new moon at or before `t`.
pub fn previous_new_moon(t: DateTime<Utc>) -> DateTime<Utc> {
    let k0 = lunation_near(t);
    (-2..=1)
        .rev()
        .map(|d| from_julian_day(lunar_phase_jde(k0 + f64::from(d), false)))
        .find(|m| *m <= t)
        .unwrap_or(t)
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Moon {
    /// 0 (new) to 1 (the next new), 0.5 full.
    pub phase: f64,
    /// Lit fraction of the disc, 0 to 1.
    pub illumination: f64,
    /// "Waxing gibbous".
    pub name: &'static str,
    /// Days since the new moon.
    pub age_days: f64,
    pub next_new: DateTime<Utc>,
    pub next_full: DateTime<Utc>,
}

pub fn moon(t: DateTime<Utc>) -> Moon {
    let prev = previous_new_moon(t);
    let next_new = next_phase(t, false);
    let span = (next_new - prev).num_seconds().max(1) as f64;
    let phase = ((t - prev).num_seconds() as f64 / span).clamp(0.0, 1.0);
    let age_days = (t - prev).num_seconds() as f64 / 86_400.0;
    let illumination = (1.0 - (2.0 * std::f64::consts::PI * phase).cos()) / 2.0;
    // Named phases cover about a day either side of the exact moment.
    let name = match phase {
        p if p < 0.034 || p >= 0.966 => "New moon",
        p if p < 0.216 => "Waxing crescent",
        p if p < 0.284 => "First quarter",
        p if p < 0.466 => "Waxing gibbous",
        p if p < 0.534 => "Full moon",
        p if p < 0.716 => "Waning gibbous",
        p if p < 0.784 => "Last quarter",
        _ => "Waning crescent",
    };
    Moon {
        phase,
        illumination,
        name,
        age_days,
        next_new,
        next_full: next_phase(t, true),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    #[test]
    fn sunrise_and_sunset_in_new_orleans() {
        // 2026-06-21 local (CDT, UTC-5). Published: about 06:00 and 20:04.
        let day = sun_day(
            at("2026-06-21T05:00:00Z"),
            at("2026-06-22T05:00:00Z"),
            29.9547,
            -90.0751,
        );
        let rise = day.sunrise.unwrap();
        let set = day.sunset.unwrap();
        assert!(
            (rise - at("2026-06-21T11:00:00Z")).num_minutes().abs() <= 4,
            "{rise}"
        );
        assert!(
            (set - at("2026-06-22T01:04:00Z")).num_minutes().abs() <= 4,
            "{set}"
        );
        assert!(day.golden_evening.unwrap().0 < set);
        assert!(day.daylight_seconds > 13 * 3600 && day.daylight_seconds < 15 * 3600);
    }

    #[test]
    fn polar_night_has_no_sunrise() {
        let day = sun_day(
            at("2026-12-21T00:00:00Z"),
            at("2026-12-22T00:00:00Z"),
            78.22,
            15.65,
        );
        assert!(day.sunrise.is_none() && day.sunset.is_none());
        assert_eq!(day.daylight_seconds, 0);
    }

    #[test]
    fn moon_phases_match_published_times() {
        // Full moon 2024-01-25 17:54 UTC; new moon 2024-02-09 22:59 UTC.
        let full = next_phase(at("2024-01-20T00:00:00Z"), true);
        assert!(
            (full - at("2024-01-25T17:54:00Z")).num_minutes().abs() < 10,
            "{full}"
        );
        let new = next_phase(at("2024-01-26T00:00:00Z"), false);
        assert!(
            (new - at("2024-02-09T22:59:00Z")).num_minutes().abs() < 10,
            "{new}"
        );
        let m = moon(at("2024-01-25T18:00:00Z"));
        assert_eq!(m.name, "Full moon");
        assert!(m.illumination > 0.99);
        let m = moon(at("2024-02-01T12:00:00Z"));
        assert!(
            m.name.starts_with("Waning") || m.name == "Last quarter",
            "{}",
            m.name
        );
    }
}
