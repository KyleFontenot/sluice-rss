//! The Reddit budget planner: fits the user's subreddit channels into a
//! monthly budget (a free tier's records, or a spend cap in dollars).
//!
//! Each channel asks for the top N posts of a listing every so often (the
//! top 25 of r/rust's day, daily). What that costs a month is
//! `N × polls a month` records on a record-priced broker (Bright Data), or
//! `pages(N) × price per page × polls` dollars on a request-priced one
//! (AnyAPI). When the total doesn't fit, the planner, in order:
//!
//! 1. polls nothing more often than daily (unless the user set an interval);
//! 2. polls slow listings less often: the week's top every 3 days, the
//!    month's, year's or all-time top weekly;
//! 3. asks for fewer posts, every channel by the same share, at least
//!    [`MIN_LIMIT`];
//! 4. pauses channels, the last added first, until the rest fit.
//!
//! The plan says honestly what was asked for and what fits: the top 300 of
//! r/news daily is about 9,100 records a month, which no 5,000-record free
//! tier covers.

use serde::Serialize;
use sluice_channels::RedditTimeframe;

use crate::RedditSort;

/// Days in an average month.
pub const DAYS_PER_MONTH: f64 = 30.44;
/// Fewest posts a planned channel asks for.
pub const MIN_LIMIT: u32 = 10;

/// One subreddit channel, as the user asked for it.
#[derive(Debug, Clone, PartialEq, Serialize, serde::Deserialize)]
pub struct Wanted {
    /// The channel, when it exists (`None` for one being added).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<i64>,
    pub subreddit: String,
    pub sort: RedditSort,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeframe: Option<RedditTimeframe>,
    /// Posts per poll.
    pub limit: u32,
    /// Hours between polls the user chose; `None`: the listing's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_hours: Option<u32>,
}

impl Wanted {
    /// The interval a listing needs by default: the day's top once a day,
    /// hot twice, new four times; slower tops daily.
    pub fn default_interval(&self) -> u32 {
        match (self.sort, self.timeframe) {
            (RedditSort::Top, Some(RedditTimeframe::Hour)) => 6,
            (RedditSort::Top, _) => 24,
            (RedditSort::Hot, _) => 12,
            (RedditSort::New, _) => 6,
        }
    }

    pub fn interval(&self) -> u32 {
        self.interval_hours
            .filter(|h| *h > 0)
            .unwrap_or_else(|| self.default_interval())
    }

    /// The slowest a planner may poll it when stretching (step 2).
    fn slowest(&self) -> u32 {
        match (self.sort, self.timeframe) {
            (RedditSort::Top, Some(RedditTimeframe::Week)) | (RedditSort::Top, None) => 72,
            (
                RedditSort::Top,
                Some(RedditTimeframe::Month | RedditTimeframe::Year | RedditTimeframe::All),
            ) => 168,
            _ => 24,
        }
    }

    pub fn label(&self) -> String {
        let listing = match (self.sort, self.timeframe) {
            (RedditSort::Top, Some(t)) => format!(
                "top of the {}",
                match t {
                    RedditTimeframe::Hour => "hour",
                    RedditTimeframe::Day => "day",
                    RedditTimeframe::Week => "week",
                    RedditTimeframe::Month => "month",
                    RedditTimeframe::Year => "year",
                    RedditTimeframe::All => "all time",
                }
            ),
            (RedditSort::Top, None) => "top of the week".into(),
            (RedditSort::Hot, _) => "hot".into(),
            (RedditSort::New, _) => "new".into(),
        };
        format!("r/{} {listing}", self.subreddit)
    }
}

/// What the budget is counted in.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(tag = "unit", rename_all = "snake_case")]
pub enum Pricing {
    /// One unit per post returned (Bright Data's free records).
    Records,
    /// Dollars per page of `page_size` posts (AnyAPI).
    UsdPerPage { usd_per_page: f64, page_size: u32 },
}

impl Pricing {
    /// Cost of one poll of `limit` posts, in the budget's unit.
    pub fn per_poll(self, limit: u32) -> f64 {
        match self {
            Self::Records => f64::from(limit),
            Self::UsdPerPage {
                usd_per_page,
                page_size,
            } => f64::from(limit.div_ceil(page_size.max(1)).max(1)) * usd_per_page,
        }
    }
}

/// The budget a plan must fit.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Budget {
    pub pricing: Pricing,
    /// Units a month the plan may use (the user's cap, at most the free
    /// allowance for a free tier).
    pub monthly: f64,
    /// Units already used this month (by channels or anything else).
    #[serde(default)]
    pub used: f64,
    /// The provider's own free allowance, when it has one (for the message).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowance: Option<f64>,
}

/// One channel in a plan.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Planned {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<i64>,
    pub label: String,
    pub requested_limit: u32,
    pub requested_interval_hours: u32,
    /// Posts per poll in the plan (0 when paused).
    pub limit: u32,
    pub interval_hours: u32,
    /// What the request would cost a month, in the budget's unit.
    pub requested_monthly: f64,
    /// What the plan costs a month.
    pub monthly: f64,
    /// Posts a month the plan brings in.
    pub monthly_posts: f64,
    /// Left out: the budget runs out before it.
    pub paused: bool,
    /// What changed and why, when anything did.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Plan {
    pub budget: Budget,
    pub channels: Vec<Planned>,
    pub requested_monthly: f64,
    pub planned_monthly: f64,
    /// Everything asked for fits as asked.
    pub fits: bool,
    /// One honest sentence about the whole plan.
    pub summary: String,
}

fn polls_per_month(interval_hours: u32) -> f64 {
    DAYS_PER_MONTH * 24.0 / f64::from(interval_hours.max(1))
}

fn every(hours: u32) -> String {
    match hours {
        24 => "daily".into(),
        h if h % 24 == 0 => format!("every {} days", h / 24),
        h => format!("every {h} h"),
    }
}

fn amount(pricing: Pricing, v: f64) -> String {
    match pricing {
        Pricing::Records => format!("{} posts", thousands(v.round() as u64)),
        Pricing::UsdPerPage { .. } => format!("${v:.2}"),
    }
}

fn thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Plans `wanted` (in the order the channels were added) within `budget`.
pub fn plan(wanted: &[Wanted], budget: Budget) -> Plan {
    let pricing = budget.pricing;
    let available = (budget.monthly - budget.used).max(0.0);
    let cost = |limit: u32, interval: u32| pricing.per_poll(limit) * polls_per_month(interval);
    let requested: Vec<f64> = wanted.iter().map(|w| cost(w.limit, w.interval())).collect();
    let requested_total: f64 = requested.iter().sum();

    // (limit, interval, paused)
    let mut state: Vec<(u32, u32, bool)> = wanted
        .iter()
        .map(|w| (w.limit.max(1), w.interval(), false))
        .collect();
    let total = |state: &[(u32, u32, bool)]| -> f64 {
        state
            .iter()
            .filter(|s| !s.2)
            .map(|(l, i, _)| cost(*l, *i))
            .sum()
    };

    if total(&state) > available {
        // 1. No more often than daily, unless the user chose.
        for (w, s) in wanted.iter().zip(state.iter_mut()) {
            if w.interval_hours.is_none() && s.1 < 24 {
                s.1 = 24;
            }
        }
    }
    if total(&state) > available {
        // 2. Slow listings less often.
        for (w, s) in wanted.iter().zip(state.iter_mut()) {
            if w.interval_hours.is_none() {
                s.1 = s.1.max(w.slowest());
            }
        }
    }
    if total(&state) > available {
        // 3. Fewer posts, by the same share for every channel.
        let current = total(&state);
        let share = (available / current).clamp(0.0, 1.0);
        for s in state.iter_mut() {
            let scaled = (f64::from(s.0) * share).floor() as u32;
            s.0 = scaled.max(MIN_LIMIT).min(s.0);
        }
        // Page-priced brokers: whole pages; trim further until it fits.
        let mut guard = 0;
        while total(&state) > available && guard < 10_000 {
            guard += 1;
            let Some(biggest) = state
                .iter_mut()
                .filter(|s| !s.2 && s.0 > MIN_LIMIT)
                .max_by_key(|s| s.0)
            else {
                break;
            };
            biggest.0 = (biggest.0 - (biggest.0 / 20).max(1)).max(MIN_LIMIT);
        }
    }
    // 4. Pause from the last added until the rest fit.
    for i in (0..state.len()).rev() {
        if total(&state) <= available {
            break;
        }
        state[i].2 = true;
    }

    let channels: Vec<Planned> = wanted
        .iter()
        .zip(&state)
        .zip(&requested)
        .map(|((w, &(limit, interval, paused)), &req)| {
            let monthly = if paused { 0.0 } else { cost(limit, interval) };
            let posts = if paused {
                0.0
            } else {
                f64::from(limit) * polls_per_month(interval)
            };
            let asked = format!("the top {} {}", w.limit, every(w.interval()));
            let note = if paused {
                Some(format!(
                    "Paused: {asked} (≈{} a month) doesn't fit what's left of the budget",
                    amount(pricing, req)
                ))
            } else if limit != w.limit || interval != w.interval() {
                Some(format!(
                    "Asked for {asked} (≈{} a month); planned the top {limit} {} (≈{})",
                    amount(pricing, req),
                    every(interval),
                    amount(pricing, monthly)
                ))
            } else {
                None
            };
            Planned {
                channel_id: w.channel_id,
                label: w.label(),
                requested_limit: w.limit,
                requested_interval_hours: w.interval(),
                limit: if paused { 0 } else { limit },
                interval_hours: interval,
                requested_monthly: req,
                monthly,
                monthly_posts: posts,
                paused,
                note,
            }
        })
        .collect();
    let planned_total: f64 = channels.iter().map(|c| c.monthly).sum();
    let fits = requested_total <= available;
    let budget_text = match (pricing, budget.allowance) {
        (Pricing::Records, Some(a)) if (a - budget.monthly).abs() > 0.5 => format!(
            "your cap of {} (the free tier is {})",
            amount(pricing, budget.monthly),
            amount(pricing, a)
        ),
        (Pricing::Records, Some(_)) => format!("the free {}", amount(pricing, budget.monthly)),
        _ => format!("your cap of {}", amount(pricing, budget.monthly)),
    };
    let used = if budget.used > 0.0 {
        format!(", {} already used this month", amount(pricing, budget.used))
    } else {
        String::new()
    };
    let summary = if wanted.is_empty() {
        format!("No subreddits yet; {budget_text} a month is available{used}.")
    } else if fits {
        format!(
            "Everything fits: ≈{} a month of {budget_text}{used}.",
            amount(pricing, requested_total)
        )
    } else {
        format!(
            "What you asked for is ≈{} a month, more than {budget_text}{used}. Planned ≈{} a month: see each channel.",
            amount(pricing, requested_total),
            amount(pricing, planned_total)
        )
    };
    Plan {
        budget,
        channels,
        requested_monthly: requested_total,
        planned_monthly: planned_total,
        fits,
        summary,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn want(sub: &str, sort: RedditSort, tf: Option<RedditTimeframe>, limit: u32) -> Wanted {
        Wanted {
            channel_id: None,
            subreddit: sub.into(),
            sort,
            timeframe: tf,
            limit,
            interval_hours: None,
        }
    }

    fn free(records: f64) -> Budget {
        Budget {
            pricing: Pricing::Records,
            monthly: records,
            used: 0.0,
            allowance: Some(5000.0),
        }
    }

    #[test]
    fn small_plans_fit_as_asked() {
        let p = plan(
            &[
                want("rust", RedditSort::Top, Some(RedditTimeframe::Day), 25),
                want(
                    "woodworking",
                    RedditSort::Top,
                    Some(RedditTimeframe::Day),
                    25,
                ),
            ],
            free(5000.0),
        );
        assert!(p.fits, "{p:?}");
        assert!((p.planned_monthly - 2.0 * 25.0 * DAYS_PER_MONTH).abs() < 0.01);
        assert!(p.channels.iter().all(|c| c.note.is_none()));
        assert!(p.summary.starts_with("Everything fits"), "{}", p.summary);
    }

    #[test]
    fn top_300_of_news_daily_does_not_fit_the_free_tier() {
        let p = plan(
            &[want(
                "news",
                RedditSort::Top,
                Some(RedditTimeframe::Day),
                300,
            )],
            free(5000.0),
        );
        assert!(!p.fits);
        assert!(
            (p.requested_monthly - 9132.0).abs() < 1.0,
            "{}",
            p.requested_monthly
        );
        let c = &p.channels[0];
        assert_eq!(c.interval_hours, 24);
        assert!(c.limit < 300 && c.limit >= 150, "{c:?}");
        assert!(p.planned_monthly <= 5000.0);
        assert!(
            c.note
                .as_deref()
                .unwrap()
                .contains("Asked for the top 300 daily"),
            "{c:?}"
        );
        assert!(p.summary.contains("9,132"), "{}", p.summary);
    }

    #[test]
    fn stretches_intervals_before_cutting_posts() {
        let p = plan(
            &[
                want("news", RedditSort::New, None, 100),
                want(
                    "askhistorians",
                    RedditSort::Top,
                    Some(RedditTimeframe::Week),
                    50,
                ),
            ],
            free(4500.0),
        );
        // new: 100 × 4/day ≈ 12,176; stretched to daily (3,044) + week's top
        // every 3 days (507) fits.
        assert_eq!(p.channels[0].interval_hours, 24);
        assert_eq!(p.channels[0].limit, 100);
        assert_eq!(p.channels[1].interval_hours, 72);
        assert!(p.planned_monthly <= 4500.0, "{p:?}");
    }

    #[test]
    fn pauses_the_last_added_when_even_minimums_do_not_fit() {
        let many: Vec<Wanted> = (0..30)
            .map(|i| {
                want(
                    &format!("s{i}"),
                    RedditSort::Top,
                    Some(RedditTimeframe::Day),
                    25,
                )
            })
            .collect();
        let p = plan(&many, free(4500.0));
        assert!(p.planned_monthly <= 4500.0);
        assert!(p.channels.last().unwrap().paused);
        assert!(!p.channels[0].paused);
        assert_eq!(p.channels[0].limit, MIN_LIMIT);
    }

    #[test]
    fn respects_what_is_already_used_and_user_intervals() {
        let mut w = want("rust", RedditSort::Hot, None, 100);
        w.interval_hours = Some(6);
        let p = plan(
            &[w],
            Budget {
                used: 4000.0,
                ..free(4500.0)
            },
        );
        assert_eq!(p.channels[0].interval_hours, 6);
        assert!(p.planned_monthly <= 500.0, "{p:?}");
    }

    #[test]
    fn dollars_by_the_page() {
        let pricing = Pricing::UsdPerPage {
            usd_per_page: 0.0012,
            page_size: 100,
        };
        assert!((pricing.per_poll(300) - 0.0036).abs() < 1e-9);
        let p = plan(
            &[want(
                "news",
                RedditSort::Top,
                Some(RedditTimeframe::Day),
                300,
            )],
            Budget {
                pricing,
                monthly: 2.0,
                used: 0.0,
                allowance: None,
            },
        );
        assert!(p.fits);
        assert!(p.summary.contains("$0.11"), "{}", p.summary);
    }
}
