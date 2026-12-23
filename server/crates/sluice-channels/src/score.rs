//! Score normalisation.
//!
//! Each post may carry a raw `engagement` number and a normalised `score`.
//! Scores are only meaningful *within a channel* (the feed composer uses them
//! to keep a busy channel's best posts); without per-channel history there is
//! no stateless way to make them strictly comparable across channels, so the
//! log scale is the compromise: `score = ln(1 + engagement)`, which maps
//! 0 → 0, 10 → 2.4, 100 → 4.6, 1 000 → 6.9, 10 000 → 9.2.
//!
//! | kind       | engagement                                    | score                          |
//! |------------|-----------------------------------------------|--------------------------------|
//! | lemmy      | post score (upvotes − downvotes)              | ln(1 + engagement)             |
//! | reddit     | post score (upvotes − downvotes)              | ln(1 + engagement)             |
//! | hackernews | points                                        | ln(1 + engagement)             |
//! | mastodon   | favourites + 2 × boosts                       | ln(1 + engagement)             |
//! | bluesky    | likes + 2 × (reposts + quotes)                | ln(1 + engagement)             |
//! | youtube    | likes (`media:starRating count`), else views ÷ 50 | ln(1 + engagement)         |
//! | github     | none                                          | releases 3, tags 2, commits 1  |
//! | rss, website | none                                        | none                           |
//!
//! `min_score` thresholds compare against the raw engagement.

/// `ln(1 + engagement)`, with negatives clamped to 0.
pub fn normalize(engagement: f64) -> f64 {
    if engagement.is_finite() && engagement > 0.0 {
        engagement.ln_1p()
    } else {
        0.0
    }
}

/// Fixed scores for GitHub: a release matters more than a tag, a tag more
/// than a commit.
pub const GITHUB_RELEASE: f64 = 3.0;
pub const GITHUB_TAG: f64 = 2.0;
pub const GITHUB_COMMIT: f64 = 1.0;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_scale() {
        assert_eq!(normalize(0.0), 0.0);
        assert_eq!(normalize(-5.0), 0.0);
        assert_eq!(normalize(f64::NAN), 0.0);
        assert!((normalize(100.0) - 4.615).abs() < 0.01);
        assert!(normalize(1000.0) > normalize(100.0));
    }
}
