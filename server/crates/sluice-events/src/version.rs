//! Version strings: comparing them and telling prereleases apart, across
//! the conventions registries use (SemVer `1.2.3-rc.1`, PEP 440 `2.0b1`,
//! `.dev`/`.post`, tags with a `v`, Docker tags like `1.27.3`).
//!
//! A version is its leading numbers (`1.2.3`) and a suffix. Numbers
//! compare numerically; with equal numbers, a prerelease suffix (alpha,
//! beta, rc, dev, nightly...) sorts below the plain release, and a post
//! release (`.post1`, `+build`) above it.

use std::cmp::Ordering;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub numbers: Vec<u64>,
    /// What follows the numbers, lowercased, without the separator.
    pub suffix: String,
}

const PRE_WORDS: [&str; 13] = [
    "dev",
    "snapshot",
    "nightly",
    "canary",
    "next",
    "experimental",
    "insiders",
    "alpha",
    "a",
    "beta",
    "b",
    "pre",
    "preview",
];

impl Version {
    /// Reads a version from a tag or version string; `None` when it doesn't
    /// start with a number (after an optional `v` or a `name-`/`release-` prefix).
    pub fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim().to_ascii_lowercase();
        // `release-1.2`, `ripgrep-14.1.0`, `v1.2`
        let start = s.find(|c: char| c.is_ascii_digit())?;
        let prefix = &s[..start];
        if !(prefix.is_empty()
            || prefix == "v"
            || prefix.ends_with('-') && prefix.len() <= 24
            || prefix.ends_with('/') && prefix.len() <= 24)
        {
            return None;
        }
        let rest = &s[start..];
        let mut numbers = Vec::new();
        let mut i = 0;
        let bytes = rest.as_bytes();
        loop {
            let begin = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if begin == i {
                break;
            }
            numbers.push(rest[begin..i].parse().unwrap_or(u64::MAX));
            // Another number follows a dot.
            if i + 1 < bytes.len() && bytes[i] == b'.' && bytes[i + 1].is_ascii_digit() {
                i += 1;
            } else {
                break;
            }
        }
        if numbers.is_empty() {
            return None;
        }
        let suffix = rest[i..].trim_start_matches(['-', '.', '_']).to_owned();
        Some(Self { numbers, suffix })
    }

    /// Whether this is a prerelease: a suffix naming one (`rc1`, `-beta.2`,
    /// `.dev0`, `b1`), or SemVer's `-anything`.
    pub fn is_prerelease(&self) -> bool {
        let s = self.suffix.as_str();
        if s.is_empty() || s.starts_with("post") || s.starts_with('+') {
            return false;
        }
        let word: String = s.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
        word == "rc" || PRE_WORDS.contains(&word.as_str())
    }

    /// Where the suffix ranks against the plain release: below for a
    /// prerelease, above for a post release, equal when there's none.
    fn suffix_rank(&self) -> i8 {
        if self.suffix.is_empty() {
            0
        } else if self.is_prerelease() {
            -1
        } else if self.suffix.starts_with("post") || self.suffix.starts_with('+') {
            1
        } else {
            // An unknown suffix (`-alpine`, `-1`): a variant, not a prerelease.
            0
        }
    }
}

/// The order of prerelease words: dev < alpha < beta < pre < rc.
fn word_rank(word: &str) -> u8 {
    match word {
        "dev" | "snapshot" | "nightly" | "canary" | "experimental" | "insiders" | "next" => 0,
        "alpha" | "a" => 1,
        "beta" | "b" => 2,
        "pre" | "preview" => 3,
        "rc" | "c" => 4,
        _ => 5,
    }
}

/// Splits a suffix into words and numbers: `rc.10` → [rc, 10].
fn chunks(s: &str) -> Vec<Result<u64, String>> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut digits = false;
    for c in s.chars() {
        let is_digit = c.is_ascii_digit();
        if !c.is_ascii_alphanumeric() || (!cur.is_empty() && is_digit != digits) {
            if !cur.is_empty() {
                out.push(if digits {
                    Ok(cur.parse().unwrap_or(u64::MAX))
                } else {
                    Err(std::mem::take(&mut cur))
                });
                cur.clear();
            }
            if !c.is_ascii_alphanumeric() {
                continue;
            }
        }
        digits = is_digit;
        cur.push(c);
    }
    if !cur.is_empty() {
        out.push(if digits {
            Ok(cur.parse().unwrap_or(u64::MAX))
        } else {
            Err(cur)
        });
    }
    out
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        let n = self.numbers.len().max(other.numbers.len());
        for i in 0..n {
            let a = self.numbers.get(i).copied().unwrap_or(0);
            let b = other.numbers.get(i).copied().unwrap_or(0);
            match a.cmp(&b) {
                Ordering::Equal => {}
                o => return o,
            }
        }
        match self.suffix_rank().cmp(&other.suffix_rank()) {
            Ordering::Equal => {}
            o => return o,
        }
        let (a, b) = (chunks(&self.suffix), chunks(&other.suffix));
        for (x, y) in a.iter().zip(&b) {
            let o = match (x, y) {
                (Ok(x), Ok(y)) => x.cmp(y),
                (Err(x), Err(y)) => word_rank(x).cmp(&word_rank(y)).then_with(|| x.cmp(y)),
                (Ok(_), Err(_)) => Ordering::Greater,
                (Err(_), Ok(_)) => Ordering::Less,
            };
            if o != Ordering::Equal {
                return o;
            }
        }
        a.len().cmp(&b.len())
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Compares two version strings; ones that don't parse sort lowest.
pub fn compare(a: &str, b: &str) -> Ordering {
    match (Version::parse(a), Version::parse(b)) {
        (Some(x), Some(y)) => x.cmp(&y),
        (Some(_), None) => Ordering::Greater,
        (None, Some(_)) => Ordering::Less,
        (None, None) => Ordering::Equal,
    }
}

/// Whether a version string is a prerelease (strings that don't parse
/// aren't).
pub fn is_prerelease(v: &str) -> bool {
    Version::parse(v).is_some_and(|v| v.is_prerelease())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orders_versions() {
        let mut v = vec![
            "1.0.0",
            "1.0.0-rc.1",
            "0.9",
            "1.0.0-alpha",
            "1.0.0-beta.2",
            "1.0.0-beta.10",
            "1.0.1",
            "v1.10.0",
            "1.2",
            "1.0.0.post1",
        ];
        v.sort_by(|a, b| compare(a, b));
        assert_eq!(
            v,
            [
                "0.9",
                "1.0.0-alpha",
                "1.0.0-beta.2",
                "1.0.0-beta.10",
                "1.0.0-rc.1",
                "1.0.0",
                "1.0.0.post1",
                "1.0.1",
                "1.2",
                "v1.10.0"
            ]
        );
        assert_eq!(compare("2.0b1", "2.0a3"), Ordering::Greater);
        assert_eq!(compare("2.0.dev1", "2.0a1"), Ordering::Less);
        assert_eq!(compare("2023.4.0b2", "2023.4.0"), Ordering::Less);
        assert_eq!(compare("ripgrep-14.1.0", "14.0.3"), Ordering::Greater);
    }

    #[test]
    fn prereleases() {
        for p in [
            "1.0.0-rc.1",
            "2.0b1",
            "3.13.0a4",
            "1.2.3.dev0",
            "5.0.0-beta",
            "2021.5.0.dev20210427",
            "6.0.0-next.3",
            "v4.0.0-pre",
        ] {
            assert!(is_prerelease(p), "{p}");
        }
        for r in [
            "1.0.0",
            "1.30.9",
            "2.0.post1",
            "1.25.3-alpine",
            "v16.0.0",
            "stable",
        ] {
            assert!(!is_prerelease(r), "{r}");
        }
        assert!(Version::parse("stable").is_none());
        assert!(Version::parse("mainline-perl").is_none());
    }
}
