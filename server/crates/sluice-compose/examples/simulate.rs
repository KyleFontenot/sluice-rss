//! Simulates a realistic week of posts and prints how each settings
//! combination composes it. Used to tune the defaults in `Tuning`.
//!
//! ```text
//! cargo run -p sluice-compose --example simulate [-- --horizon-mult 6 --horizon-min-hours 1
//!     --qwindow-days 3 --score-slots 4 --seed 7 --rows 60]
//! ```
//!
//! Channels (letter, what, rate, weight):
//!   H  Hacker News      ~100/day, points-like scores (heavy tail)  weight 3
//!   R  Reddit            ~30/day, upvote-like scores              weight 2
//!   Y  YouTube channel     1/day                                   weight 1
//!   G  GitHub releases   ~10/week in bursts of 1–5 within 10 min   weight 1
//!   B  Blog                2/week                                  weight 1
//!
//! Table markers: `^` = pulled ahead of a newer post (out of chronological
//! order), `-N` = N posts of that channel were trimmed since its previous
//! item.

use std::collections::HashMap;

use sluice_compose::{
    ChannelInput, Item, MemorySource, Order, Post, Settings, Tuning, compose_tuned,
};

const HOUR: i64 = 3600;
const DAY: i64 = 24 * HOUR;
const NOW: i64 = 1_800_000_000;

/// splitmix64: tiny deterministic PRNG so the example needs no dependency.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    /// Uniform in (0, 1].
    fn unit(&mut self) -> f64 {
        ((self.next() >> 11) as f64 + 1.0) / (1u64 << 53) as f64
    }
    fn exp(&mut self, mean: f64) -> f64 {
        -mean * self.unit().ln()
    }
    /// Pareto-ish heavy tail: most small, a few huge.
    fn points(&mut self, scale: f64) -> f64 {
        (scale * (self.unit().powf(-0.6) - 1.0)).round().min(5000.0)
    }
}

struct Spec {
    letter: char,
    id: i64,
    weight: f64,
}

const SPECS: [Spec; 5] = [
    Spec {
        letter: 'H',
        id: 1,
        weight: 3.0,
    },
    Spec {
        letter: 'R',
        id: 2,
        weight: 2.0,
    },
    Spec {
        letter: 'Y',
        id: 3,
        weight: 1.0,
    },
    Spec {
        letter: 'G',
        id: 4,
        weight: 1.0,
    },
    Spec {
        letter: 'B',
        id: 5,
        weight: 1.0,
    },
];

fn post(out: &mut Vec<(i64, Post)>, ch: i64, age: f64, score: f64) {
    // ids are assigned once everything is generated
    out.push((
        ch,
        Post {
            id: 0,
            published: NOW - age as i64,
            score,
        },
    ));
}

fn week(seed: u64) -> Vec<(i64, Post)> {
    let mut rng = Rng(seed);
    let mut out = Vec::new();
    let span = 7.0 * DAY as f64;
    let day = DAY as f64;
    // HN and Reddit: Poisson processes with points-like scores
    for (ch, per_day, scale) in [(1, 100.0, 40.0), (2, 30.0, 150.0)] {
        let mut t = rng.exp(day / per_day);
        while t < span {
            let s = rng.points(scale);
            post(&mut out, ch, t, s);
            t += rng.exp(day / per_day);
        }
    }
    // YouTube: one a day, roughly the same hour
    for d in 0..7 {
        let t = (f64::from(d) + 0.3) * day + rng.exp(2.0 * HOUR as f64);
        let s = rng.points(1000.0);
        post(&mut out, 3, t, s);
    }
    // GitHub: ~3.5 bursts a week of 1–5 releases within ~10 minutes (~10/week)
    let mut t = rng.exp(day * 7.0 / 3.5);
    while t < span {
        let n = 1 + rng.next() % 5;
        for _ in 0..n {
            let dt = 600.0 * rng.unit();
            post(&mut out, 4, t + dt, 0.0);
        }
        t += rng.exp(day * 7.0 / 3.5);
    }
    // Blog: twice a week
    for d in [1.7, 5.1] {
        post(&mut out, 5, d * day, 0.0);
    }
    for (i, (_, p)) in out.iter_mut().enumerate() {
        p.id = i as i64 + 1;
    }
    out
}

fn age(t: i64) -> String {
    let a = NOW - t;
    if a >= DAY {
        format!("{}d{:02}h", a / DAY, (a % DAY) / HOUR)
    } else {
        format!("{}h{:02}m", a / HOUR, (a % HOUR) / 60)
    }
}

fn letter(ch: i64) -> char {
    SPECS.iter().find(|s| s.id == ch).map_or('?', |s| s.letter)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let arg = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .and_then(|v| v.parse::<f64>().ok())
    };
    let mut tuning = Tuning::default();
    if let Some(m) = arg("--horizon-mult") {
        tuning.horizon_gap_multiple = m;
    }
    if let Some(d) = arg("--qwindow-days") {
        tuning.quantity_window = (d * DAY as f64) as i64;
    }
    if let Some(h) = arg("--horizon-min-hours") {
        tuning.horizon_min = (h * HOUR as f64) as i64;
    }
    if let Some(s) = arg("--score-slots") {
        tuning.score_slots = s;
    }
    let seed = arg("--seed").map_or(7, |s| s as u64);
    let rows = arg("--rows").map_or(60, |r| r as usize);

    let posts = week(seed);
    let by_id: HashMap<i64, (i64, Post)> = posts.iter().map(|&(c, p)| (p.id, (c, p))).collect();
    let channels: Vec<ChannelInput> = SPECS
        .iter()
        .map(|s| ChannelInput {
            id: s.id,
            weight: s.weight,
        })
        .collect();
    let total_w: f64 = SPECS.iter().map(|s| s.weight).sum();

    println!("Simulated week: {} posts", posts.len());
    for s in &SPECS {
        let n = posts.iter().filter(|(c, _)| *c == s.id).count();
        println!(
            "  {} weight {} ({:.0}%), {n} posts",
            s.letter,
            s.weight,
            100.0 * s.weight / total_w
        );
    }
    println!("{tuning:?}\n");

    let mut combos = Vec::new();
    for order in [Order::Chronological, Order::Diverse, Order::StrictlyDiverse] {
        for overflow in [true, false] {
            combos.push(Settings {
                use_proportions: true,
                order,
                allow_quantity_overflow: overflow,
            });
        }
    }

    for s in combos {
        let mut src = MemorySource::new(posts.iter().copied());
        let page = compose_tuned(&channels, &s, &tuning, &mut src, None, 100);
        let items = &page.items;
        println!(
            "=== {:?}, quantity overflow {} ===",
            s.order,
            if s.allow_quantity_overflow {
                "allowed"
            } else {
                "off"
            }
        );
        print_table(items, &page.skipped, &by_id, rows);
        // shares of the first 100
        let n = items.len().max(1) as f64;
        let mut line = String::from("share of first 100 (target): ");
        for sp in &SPECS {
            let k = items.iter().filter(|i| i.channel_id == sp.id).count();
            line += &format!(
                "{} {:>2.0}% ({:.0}%)  ",
                sp.letter,
                100.0 * k as f64 / n,
                100.0 * sp.weight / total_w
            );
        }
        println!("{line}");
        // how far posts were pulled ahead, and how long same-channel runs get
        let mut pulls: Vec<i64> = (0..items.len())
            .filter_map(|i| {
                let newest_later = items[i + 1..].iter().map(|l| l.published).max()?;
                (newest_later > items[i].published).then(|| newest_later - items[i].published)
            })
            .collect();
        pulls.sort_unstable();
        let longest_run = items
            .chunk_by(|a, b| a.channel_id == b.channel_id)
            .map(<[Item]>::len)
            .max()
            .unwrap_or(0);
        let median_pull = pulls.get(pulls.len() / 2).copied().unwrap_or(0);
        let max_pull = pulls.last().copied().unwrap_or(0);
        println!(
            "pulled ahead: {} items (median {}, max {}), longest same-channel run {longest_run}",
            pulls.len(),
            age(NOW - median_pull),
            age(NOW - max_pull),
        );
        if !page.skipped.is_empty() {
            let mean = |v: &[&Item]| {
                let total: f64 = v.iter().map(|i| by_id[&i.post_id].1.score).sum();
                total / v.len().max(1) as f64
            };
            let kept: Vec<&Item> = items.iter().filter(|i| i.channel_id <= 2).collect();
            let gone: Vec<&Item> = page.skipped.iter().filter(|i| i.channel_id <= 2).collect();
            println!(
                "H+R mean score: kept {:.0}, trimmed {:.0}",
                mean(&kept),
                mean(&gone)
            );
        }
        let span = items.last().map_or(0, |i| NOW - i.published);
        println!(
            "first {} items reach back {}, {} trimmed, {} calls to the source\n",
            items.len(),
            age(NOW - span),
            page.skipped.len(),
            src.calls()
        );
    }
}

fn print_table(items: &[Item], skipped: &[Item], by_id: &HashMap<i64, (i64, Post)>, rows: usize) {
    // trimmed posts per channel, by the time they were published
    let mut cells = Vec::new();
    let mut prev: HashMap<i64, i64> = HashMap::new();
    for (i, it) in items.iter().take(rows).enumerate() {
        let pulled = items[i + 1..]
            .iter()
            .any(|later| later.published > it.published);
        let newer_than = prev.get(&it.channel_id).copied().unwrap_or(i64::MAX);
        let trimmed = skipped
            .iter()
            .filter(|s| {
                s.channel_id == it.channel_id
                    && s.published < newer_than
                    && s.published > it.published
            })
            .count();
        prev.insert(it.channel_id, it.published);
        let score = by_id.get(&it.post_id).map_or(0.0, |(_, p)| p.score);
        let mark = match (pulled, trimmed) {
            (true, 0) => "^".to_string(),
            (true, n) => format!("^-{n}"),
            (false, 0) => String::new(),
            (false, n) => format!("-{n}"),
        };
        cells.push(format!(
            "{:>3} {} {:>7} {:>5} {:<5}",
            i + 1,
            letter(it.channel_id),
            age(it.published),
            score,
            mark
        ));
    }
    let per_col = cells.len().div_ceil(3).max(1);
    for r in 0..per_col {
        let line: Vec<&str> = (0..3)
            .filter_map(|c| cells.get(c * per_col + r).map(String::as_str))
            .collect();
        println!("  {}", line.join("  |  "));
    }
}
