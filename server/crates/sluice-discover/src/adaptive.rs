//! Adaptive proportions: an opt-in, per-Feed nudge of channel weights
//! toward the channels whose posts the user engages with.
//!
//! Engagement comes from the same signals as Discover, on the user's own
//! entries: starring, reading for a while (dwell, scaled by length),
//! opening, bouncing straight back. Per channel, decayed evidence for and
//! against gives a preference in (-1, 1) as in the [model](crate::model),
//! and the channel's weight in the Feed is multiplied by
//!
//! ```text
//! factor = 1 + MAX_NUDGE × pref        (between 0.6 and 1.4)
//! ```
//!
//! Bounded (a channel can never be pushed out or take over), explained (the
//! factor and its evidence are shown in the Feed's settings) and reversible
//! (turning it off restores the weights the user set, which are never
//! changed).

/// The most a weight moves either way.
pub const MAX_NUDGE: f64 = 0.4;
/// Half-life of engagement, in days.
pub const HALF_LIFE_DAYS: f64 = 21.0;
/// Pseudo-count: evidence needed before the nudge is large.
const PRIOR: f64 = 4.0;
/// Below this much evidence a channel isn't nudged at all.
const MIN_EVIDENCE: f64 = 1.0;

/// One engagement signal on a channel's post: its value (see
/// [`crate::signal_value`]) and when (unix s).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Engagement {
    pub channel_id: i64,
    pub value: f64,
    pub at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Nudge {
    pub channel_id: i64,
    /// What the weight is multiplied by.
    pub factor: f64,
    /// Decayed evidence for and against.
    pub pos: f64,
    pub neg: f64,
}

/// Nudges for the channels in `channel_ids`, from `signals` at `now`.
/// Channels without enough evidence get factor 1.
pub fn nudges(channel_ids: &[i64], signals: &[Engagement], now: i64) -> Vec<Nudge> {
    channel_ids
        .iter()
        .map(|&id| {
            let (mut pos, mut neg) = (0.0, 0.0);
            for s in signals.iter().filter(|s| s.channel_id == id) {
                #[allow(clippy::cast_precision_loss)]
                let age = (now - s.at).max(0) as f64 / 86_400.0;
                let v = s.value * 0.5f64.powf(age / HALF_LIFE_DAYS);
                if v > 0.0 {
                    pos += v;
                } else {
                    neg -= v;
                }
            }
            let factor = if pos + neg < MIN_EVIDENCE {
                1.0
            } else {
                let pref = (pos - neg) / (pos + neg + PRIOR);
                1.0 + MAX_NUDGE * pref
            };
            Nudge {
                channel_id: id,
                factor,
                pos,
                neg,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engagement_moves_weights_within_bounds() {
        let mut signals = Vec::new();
        for i in 0..50 {
            signals.push(Engagement {
                channel_id: 1,
                value: 2.0,
                at: i,
            });
            signals.push(Engagement {
                channel_id: 2,
                value: -0.4,
                at: i,
            });
        }
        signals.push(Engagement {
            channel_id: 3,
            value: 0.5,
            at: 0,
        });
        let n = nudges(&[1, 2, 3, 4], &signals, 100);
        assert!(n[0].factor > 1.3 && n[0].factor <= 1.0 + MAX_NUDGE);
        assert!(n[1].factor < 0.8 && n[1].factor >= 1.0 - MAX_NUDGE);
        assert_eq!(n[2].factor, 1.0, "too little evidence");
        assert_eq!(n[3].factor, 1.0, "nothing known");
    }

    #[test]
    fn old_engagement_fades() {
        let signals = [Engagement {
            channel_id: 1,
            value: 2.0,
            at: 0,
        }; 10];
        let fresh = nudges(&[1], &signals, 0)[0].factor;
        let old = nudges(&[1], &signals, 60 * 86_400)[0].factor;
        assert!(fresh > old && old > 1.0);
    }
}
