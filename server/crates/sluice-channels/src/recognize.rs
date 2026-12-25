//! Parsing user input into candidate channels. Pure: no network.
//!
//! Accepted input, besides full URLs of every supported site:
//!
//! | input                                  | candidate                                   |
//! |----------------------------------------|---------------------------------------------|
//! | `!woodworking@lemmy.ca`, `https://lemmy.world/c/rust`, `https://lemmy.world/c/rust@programming.dev` | Lemmy community |
//! | `!woodworking`                         | Lemmy community guesses on big instances ([`Confidence::Guess`]) |
//! | `!woodworking@lemmy.ca 50`, `… top`    | … with `min_score` 50 / sort                |
//! | `https://lemmy.ml/u/name`, `@name@lemmy.ml` (known Lemmy instance) | Lemmy user |
//! | `https://instance/feeds/c/name.xml`    | Lemmy community (scores, unlike the RSS feed) |
//! | `r/woodworking`, `/r/x`, `r/a+b`       | subreddit (resolves only with a data provider: see [`crate::brokered`]), then a Lemmy guess for the name |
//! | `instagram.com/nasa`, `ig:nasa`, `instagram:nasa`, `@nasa on instagram` | Instagram account (data provider) |
//! | `tiktok.com/@nasa`, `tiktok:nasa`, `@nasa on tiktok` | TikTok account (data provider) |
//! | `u/name`, `/u/name`, `/user/name`      | Reddit user (unsupported)                   |
//! | `r/woodworking 500`, `r/x top 1k`      | … with `min_score` 500 / sort top           |
//! | `hn`, `hn 100`, `hn show 50`, `Hacker News front page with 100+ points` | Hacker News list + `min_score` |
//! | `@user@instance.social`                | Mastodon account (resolving falls back to a Lemmy user when the server is Lemmy) |
//! | `#tag@instance.social`                 | Mastodon hashtag                            |
//! | `@handle` (no dot)                     | YouTube handle                              |
//! | `@name.bsky.social`, `name.bsky.social`, `@domain.tld`, `did:plc:…` | Bluesky account |
//! | `#tag`                                 | Bluesky hashtag, then Mastodon hashtag on mastodon.social |
//! | `github:owner/repo`, `gh:owner/repo`   | GitHub releases (then tags, commits)        |
//! | `owner/repo`                           | GitHub, low confidence                      |
//! | `UC…` (24-char channel id)             | YouTube channel                             |
//! | `example.com`, `example.com/blog`      | like `https://…`                            |
//! | a bare name (`woodworking`, `The Verge`) | guesses (`!woodworking@lemmy.world`, `https://theverge.com`) with [`Confidence::Guess`]; use [`crate::search`] for a real pick-list |
//!
//! A trailing threshold (`500`, `500+`, `>=500`, `1k`, `100 points`,
//! `min 50`) sets `min_score` on kinds that support it (lemmy, reddit,
//! hackernews, mastodon, bluesky); a sort word (`hot`, `new`, `active` or
//! `rising`, `top` (the past week), `top day`, `top month`) sets the
//! listing of Lemmy and Reddit channels.

use url::Url;

use crate::lemmy;
use crate::types::*;

/// Parses `input` into candidate channels, most likely first. Empty when the
/// input can't be a channel.
pub fn recognize(input: &str) -> Vec<Candidate> {
    let input = input.trim();
    if input.is_empty() {
        return Vec::new();
    }
    if let Some(c) = hackernews_phrase(input) {
        return vec![c];
    }
    if let Some(c) = worldnews_phrase(input) {
        return vec![c];
    }
    if let Some(c) = content_phrase(input) {
        return c;
    }
    if let Some(c) = brokered_phrase(input) {
        return vec![c];
    }

    // Split off trailing modifiers ("r/x top 500").
    let mut tokens: Vec<&str> = input.split_whitespace().collect();
    let mut mods = Modifiers::default();
    if tokens.len() > 1
        && let Some(m) = Modifiers::parse(&tokens[1..])
    {
        mods = m;
        tokens.truncate(1);
    }
    let head = tokens.join(" ");

    let mut out = if tokens.len() == 1 {
        single(&head, &mods)
    } else {
        Vec::new()
    };
    if out.is_empty() {
        out = name_guesses(&head, &mods);
    }
    dedupe(out)
}

/// `ig:nasa`, `instagram:nasa`, `tiktok:nasa`, `tt:nasa`, `@nasa on
/// instagram`, `nasa on tiktok`: an account read through a data provider.
fn brokered_phrase(input: &str) -> Option<Candidate> {
    let lower = input.trim().to_ascii_lowercase();
    let (platform, handle) = if let Some((p, h)) = lower.split_once(':') {
        (p.trim(), h.trim())
    } else {
        let words: Vec<&str> = lower.split_whitespace().collect();
        match words.as_slice() {
            [h, "on", p] => (*p, *h),
            _ => return None,
        }
    };
    let handle = handle.trim_start_matches('@');
    match platform {
        "ig" | "instagram" if crate::brokered::is_instagram_handle(handle) => {
            Some(instagram(handle, Confidence::High))
        }
        "tt" | "tiktok" if crate::brokered::is_tiktok_handle(handle) => {
            Some(tiktok(handle, Confidence::High))
        }
        _ => None,
    }
}

fn instagram(handle: &str, confidence: Confidence) -> Candidate {
    let config = ChannelConfig::Instagram(InstagramConfig::new(handle.to_ascii_lowercase()));
    Candidate {
        label: format!("Instagram account @{}", handle.to_ascii_lowercase()),
        spec: crate::brokered::resolve(&config),
        confidence,
    }
}

fn tiktok(handle: &str, confidence: Confidence) -> Candidate {
    let config = ChannelConfig::Tiktok(TiktokConfig::new(handle.to_ascii_lowercase()));
    Candidate {
        label: format!("TikTok account @{}", handle.to_ascii_lowercase()),
        spec: crate::brokered::resolve(&config),
        confidence,
    }
}

fn instagram_url(segs: &[&str]) -> Vec<Candidate> {
    match segs {
        [user, ..]
            if crate::brokered::is_instagram_handle(user)
                && !matches!(
                    *user,
                    "p" | "reel" | "reels" | "explore" | "stories" | "tv" | "accounts" | "direct"
                ) =>
        {
            vec![instagram(user, Confidence::High)]
        }
        _ => Vec::new(),
    }
}

fn tiktok_url(segs: &[&str]) -> Vec<Candidate> {
    match segs {
        [user, ..] if user.starts_with('@') && crate::brokered::is_tiktok_handle(&user[1..]) => {
            vec![tiktok(&user[1..], Confidence::High)]
        }
        _ => Vec::new(),
    }
}

/// "world news" (and close spellings): the World News channel with the
/// default outlets.
fn worldnews_phrase(input: &str) -> Option<Candidate> {
    let norm: String = input
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect();
    matches!(norm.as_str(), "worldnews" | "topstories" | "news").then(|| Candidate {
        spec: ChannelSpec {
            title: Some("World News".into()),
            ..ChannelSpec::new(ChannelConfig::Worldnews(
                crate::worldnews::WorldnewsConfig::default(),
            ))
        },
        label: "World News: top stories from many outlets".into(),
        confidence: Confidence::High,
    })
}

/// Content channels named by a phrase or prefix: `apod`, `wikipedia`,
/// `on this day`, `wikipedia:de`, `letterboxd:name`, `watch: query` /
/// `keyword: query` (a keyword watch on news and Hacker News).
fn content_phrase(input: &str) -> Option<Vec<Candidate>> {
    let lower = input.trim().to_lowercase();
    let norm: String = lower.chars().filter(|c| c.is_alphanumeric()).collect();
    let high = |config: ChannelConfig, label: String| {
        let title = label_title(&config);
        let mut spec = ChannelSpec::new(config);
        spec.title = title;
        Candidate {
            spec,
            label,
            confidence: Confidence::High,
        }
    };
    if matches!(
        norm.as_str(),
        "apod" | "nasaapod" | "astronomypictureoftheday" | "astronomypicture"
    ) {
        return Some(vec![high(
            ChannelConfig::Apod(ApodConfig::default()),
            "NASA’s Astronomy Picture of the Day".into(),
        )]);
    }
    let daily = |lang: &str, sections: Vec<WikiSection>| {
        high(
            ChannelConfig::Wikipedia(WikipediaConfig {
                lang: lang.to_owned(),
                target: WikipediaTarget::Daily { sections },
            }),
            format!("Wikipedia ({lang}) daily: on this day, featured article, picture of the day"),
        )
    };
    let all = || {
        vec![
            WikiSection::Onthisday,
            WikiSection::Featured,
            WikiSection::Picture,
            WikiSection::News,
        ]
    };
    match norm.as_str() {
        "wikipedia" | "wikipediatoday" | "wikipediadaily" => return Some(vec![daily("en", all())]),
        "onthisday" | "thisday" | "todayinhistory" => {
            let mut c = daily("en", vec![WikiSection::Onthisday]);
            c.label = "On this day, from Wikipedia".into();
            return Some(vec![c]);
        }
        _ => {}
    }
    for prefix in ["wikipedia:", "wiki:"] {
        if let Some(lang) = lower.strip_prefix(prefix) {
            let lang = lang.trim();
            if (2..=12).contains(&lang.len())
                && lang.chars().all(|c| c.is_ascii_lowercase() || c == '-')
            {
                return Some(vec![daily(lang, all())]);
            }
        }
    }
    if let Some(user) = lower.strip_prefix("letterboxd:") {
        let user = user.trim().trim_start_matches('@');
        if crate::reviews::is_letterboxd_name(user) {
            return Some(vec![high(
                ChannelConfig::Letterboxd(LetterboxdConfig {
                    username: user.to_owned(),
                }),
                format!("Letterboxd diary of {user}"),
            )]);
        }
    }
    for prefix in ["watch:", "keyword:", "watch ", "keyword "] {
        if lower.starts_with(prefix) {
            let query = input.trim()[prefix.len()..]
                .trim()
                .trim_start_matches(':')
                .trim();
            if query.is_empty() || query.len() > 200 {
                return None;
            }
            let config = KeywordConfig::new(query);
            return Some(vec![high(
                ChannelConfig::Keyword(config),
                format!("Watch for “{query}” in the news and on Hacker News"),
            )]);
        }
    }
    None
}

/// True when the input looks like a name rather than an address: the
/// candidates `recognize` returns for it are only guesses, so offer
/// [`crate::search`] results.
pub fn is_name_query(input: &str) -> bool {
    let c = recognize(input);
    !c.is_empty() && c.iter().all(|c| c.confidence == Confidence::Guess)
}

#[derive(Debug, Default, Clone, Copy)]
struct Modifiers {
    min_score: Option<i64>,
    sort: Option<SortWord>,
}

/// A listing named in the input, mapped onto each kind's sorts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SortWord {
    Hot,
    New,
    Active,
    /// "top" alone: the past week.
    Top,
    TopDay,
    TopWeek,
    TopMonth,
}

impl SortWord {
    fn parse(w: &str) -> Option<Self> {
        Some(match w {
            "hot" => Self::Hot,
            "new" | "newest" => Self::New,
            "rising" | "active" => Self::Active,
            "top" => Self::Top,
            "day" | "today" | "topday" | "top_day" | "daily" => Self::TopDay,
            "week" | "topweek" | "top_week" | "weekly" => Self::TopWeek,
            "month" | "topmonth" | "top_month" | "monthly" => Self::TopMonth,
            _ => return None,
        })
    }

    /// `top` followed by `day` is the day's top.
    fn merge(self, next: Self) -> Option<Self> {
        let is_top = |s: Self| matches!(s, Self::TopDay | Self::TopWeek | Self::TopMonth);
        match (self, next) {
            (Self::Top, n) if is_top(n) => Some(n),
            (s, Self::Top) if is_top(s) => Some(s),
            _ => None,
        }
    }

    fn reddit(self) -> RedditSort {
        match self {
            Self::Hot => RedditSort::Hot,
            Self::New => RedditSort::New,
            Self::Active => RedditSort::Rising,
            Self::Top | Self::TopDay | Self::TopWeek | Self::TopMonth => RedditSort::Top,
        }
    }

    fn lemmy(self) -> LemmySort {
        match self {
            Self::Hot => LemmySort::Hot,
            Self::New => LemmySort::New,
            Self::Active => LemmySort::Active,
            Self::Top | Self::TopWeek => LemmySort::TopWeek,
            Self::TopDay => LemmySort::TopDay,
            Self::TopMonth => LemmySort::TopMonth,
        }
    }
}

impl Modifiers {
    /// Parses words after the channel: a number and/or a Reddit sort.
    /// `None` when any word isn't a modifier.
    fn parse(words: &[&str]) -> Option<Self> {
        let mut m = Self::default();
        for w in words {
            let w = w.to_ascii_lowercase();
            let w = w.trim_matches(|c| c == ',' || c == '.');
            if matches!(
                w,
                "points"
                    | "point"
                    | "pts"
                    | "upvotes"
                    | "votes"
                    | "score"
                    | "min"
                    | "min_score"
                    | "with"
                    | "at"
                    | "least"
                    | "+"
                    | "or"
                    | "more"
                    | "over"
                    | "above"
            ) {
                continue;
            }
            if let Some(sort) = SortWord::parse(w) {
                m.sort = match m.sort {
                    None => Some(sort),
                    Some(prev) => Some(prev.merge(sort)?),
                };
                continue;
            }
            let n = parse_threshold(w)?;
            if m.min_score.replace(n).is_some() {
                return None;
            }
        }
        Some(m)
    }

    fn apply(&self, mut config: ChannelConfig) -> ChannelConfig {
        match &mut config {
            ChannelConfig::Reddit(c) => {
                if self.min_score.is_some() {
                    c.min_score = self.min_score;
                }
                if let Some(s) = self.sort {
                    c.sort = s.reddit();
                }
            }
            ChannelConfig::Lemmy(c) => {
                if self.min_score.is_some() {
                    c.min_score = self.min_score;
                }
                if let Some(s) = self.sort {
                    c.sort = Some(s.lemmy());
                }
            }
            ChannelConfig::Hackernews(c) if self.min_score.is_some() => {
                c.min_score = self.min_score
            }
            ChannelConfig::Mastodon(c) if self.min_score.is_some() => c.min_score = self.min_score,
            ChannelConfig::Bluesky(c) if self.min_score.is_some() => c.min_score = self.min_score,
            _ => {}
        }
        config
    }
}

fn reddit_sort(w: &str) -> Option<RedditSort> {
    Some(match w {
        "hot" => RedditSort::Hot,
        "new" => RedditSort::New,
        "rising" => RedditSort::Rising,
        "top" => RedditSort::Top,
        _ => return None,
    })
}

/// "500", "500+", ">500", ">=500", "≥500", "1k", "1.5k".
fn parse_threshold(w: &str) -> Option<i64> {
    let w = w
        .trim_start_matches(">=")
        .trim_start_matches('≥')
        .trim_start_matches('>')
        .trim_end_matches('+');
    if let Some(k) = w.strip_suffix('k') {
        let n: f64 = k.parse().ok()?;
        return (n.is_finite() && n >= 0.0).then(|| (n * 1000.0).round() as i64);
    }
    let n: i64 = w.parse().ok()?;
    (n >= 0).then_some(n)
}

fn cand(
    config: ChannelConfig,
    mods: &Modifiers,
    label: String,
    confidence: Confidence,
) -> Candidate {
    let config = mods.apply(config);
    let title = label_title(&config);
    let mut spec = ChannelSpec::new(config);
    spec.title = title;
    Candidate {
        spec,
        label,
        confidence,
    }
}

/// A title hint shown before resolution.
fn label_title(config: &ChannelConfig) -> Option<String> {
    Some(match config {
        ChannelConfig::Reddit(c) => match &c.target {
            RedditTarget::Subreddit { name } => format!("r/{name}"),
            RedditTarget::User { name } => format!("u/{name}"),
        },
        ChannelConfig::Github(c) => format!("{}/{}", c.owner, c.repo),
        ChannelConfig::Hackernews(c) => hn_title(c),
        ChannelConfig::Mastodon(c) => match &c.target {
            MastodonTarget::Account { username, .. } => format!("@{username}@{}", c.instance),
            MastodonTarget::Hashtag { tag } => format!("#{tag} on {}", c.instance),
        },
        ChannelConfig::Bluesky(c) => match &c.target {
            BlueskyTarget::Account { actor, .. } => format!("@{actor}"),
            BlueskyTarget::Hashtag { tag } => format!("#{tag} on Bluesky"),
            BlueskyTarget::Feed { name, .. } | BlueskyTarget::List { name, .. } => {
                return name.clone();
            }
        },
        ChannelConfig::Keyword(c) => crate::keyword::title(c),
        ChannelConfig::Wikipedia(c) => crate::wikipedia::title(c),
        ChannelConfig::Apod(_) => "Astronomy Picture of the Day".into(),
        ChannelConfig::Letterboxd(c) => format!("{} on Letterboxd", c.username),
        ChannelConfig::Youtube(c) => match &c.target {
            YoutubeTarget::Handle { handle } => format!("@{handle}"),
            _ => return None,
        },
        ChannelConfig::Lemmy(c) => lemmy::title(c).unwrap_or_else(|| lemmy::address(c)),
        _ => return None,
    })
}

pub(crate) fn hn_title(c: &HackernewsConfig) -> String {
    let list = match c.list {
        HnList::Front => "front page",
        HnList::Newest => "newest",
        HnList::Best => "best",
        HnList::Show => "Show HN",
        HnList::Ask => "Ask HN",
    };
    match c.min_score {
        Some(n) => format!("Hacker News {list} ({n}+ points)"),
        None => format!("Hacker News {list}"),
    }
}

// ---------------------------------------------------------------------------
// Hacker News phrases

fn hackernews_phrase(input: &str) -> Option<Candidate> {
    let lower = input.to_lowercase();
    let words: Vec<&str> = lower
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|w| !w.is_empty())
        .collect();
    let first = *words.first()?;
    let (rest_start, from_url) = if matches!(first, "hn" | "hackernews" | "ycombinator") {
        (1, None)
    } else if first == "hacker" && words.get(1) == Some(&"news") {
        (2, None)
    } else if first.contains("news.ycombinator.com") {
        (1, Some(first))
    } else {
        return None;
    };

    let mut list = None;
    if let Some(u) = from_url {
        let with_scheme = if u.contains("://") {
            u.to_owned()
        } else {
            format!("https://{u}")
        };
        let url = Url::parse(&with_scheme).ok()?;
        list = Some(match url.path().trim_end_matches('/') {
            "" | "/news" | "/front" => HnList::Front,
            "/newest" => HnList::Newest,
            "/best" => HnList::Best,
            "/show" | "/shownew" => HnList::Show,
            "/ask" => HnList::Ask,
            _ => HnList::Front,
        });
    }
    let mut min_score = None;
    for w in &words[rest_start..] {
        let set = match *w {
            "front" | "frontpage" | "home" | "top" => Some(HnList::Front),
            "new" | "newest" | "latest" => Some(HnList::Newest),
            "best" => Some(HnList::Best),
            "show" => Some(HnList::Show),
            "ask" => Some(HnList::Ask),
            _ => None,
        };
        if let Some(l) = set {
            list.get_or_insert(l);
        } else if let Some(n) = parse_threshold(w) {
            min_score.get_or_insert(n);
        }
        // Other words ("page", "with", "points", "hn") are filler.
    }
    let config = HackernewsConfig {
        list: list.unwrap_or_default(),
        min_score,
    };
    let label = hn_title(&config);
    let mut spec = ChannelSpec::new(ChannelConfig::Hackernews(config));
    spec.title = Some(label.clone());
    Some(Candidate {
        spec,
        label,
        confidence: Confidence::High,
    })
}

// ---------------------------------------------------------------------------
// Single-token input

fn single(token: &str, mods: &Modifiers) -> Vec<Candidate> {
    let lower = token.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return match Url::parse(token) {
            Ok(url) if url.host_str().is_some() => from_url(&url, mods),
            _ => Vec::new(),
        };
    }
    if let Some(rest) = lower
        .strip_prefix("github:")
        .or_else(|| lower.strip_prefix("gh:"))
    {
        let rest = &token[token.len() - rest.len()..];
        let url = format!("https://github.com/{}", rest.trim_start_matches('/'));
        return Url::parse(&url)
            .ok()
            .map(|u| github_url(&u, mods))
            .unwrap_or_default();
    }
    if let Some(c) = reddit_shorthand(token, mods) {
        return with_lemmy_suggestion(c, mods);
    }
    if let Some(rest) = token.strip_prefix('!') {
        return lemmy_bang(rest, mods);
    }
    if let Some(rest) = token.strip_prefix('@') {
        return at_handle(rest, mods);
    }
    if let Some(rest) = token.strip_prefix('#') {
        return hashtag(rest, mods);
    }
    if lower.starts_with("did:plc:") || lower.starts_with("did:web:") {
        return vec![bluesky_account(token, mods, Confidence::High)];
    }
    if lower.ends_with(".bsky.social") && valid_host(&lower) {
        return vec![bluesky_account(&lower, mods, Confidence::High)];
    }
    if is_youtube_channel_id(token) {
        return vec![cand(
            ChannelConfig::Youtube(YoutubeConfig {
                target: YoutubeTarget::Channel {
                    id: token.to_owned(),
                },
                include_shorts: true,
            }),
            mods,
            format!("YouTube channel {token}"),
            Confidence::Medium,
        )];
    }
    // user@instance.social without the leading @.
    if let Some((user, host)) = token.split_once('@')
        && is_username(user)
        && valid_host(host)
    {
        if lemmy::is_known(&host.to_ascii_lowercase()) && lemmy::is_name(user) {
            return vec![lemmy_candidate(
                host,
                LemmyTarget::User {
                    name: user.to_owned(),
                },
                mods,
                Confidence::Low,
            )];
        }
        return vec![mastodon_account(host, user, mods, Confidence::Low)];
    }
    // A host, with or without a path.
    let host_part = token.split(['/', '?', '#']).next().unwrap_or("");
    if valid_host(host_part)
        && let Ok(url) = Url::parse(&format!("https://{token}"))
    {
        return from_url(&url, mods);
    }
    // owner/repo
    if let Some((owner, repo)) = token.split_once('/')
        && !matches!(owner.to_ascii_lowercase().as_str(), "r" | "u" | "user")
        && is_github_owner(owner)
        && is_github_repo(repo)
    {
        return vec![github(
            owner,
            repo,
            GithubTrack::Releases,
            mods,
            Confidence::Low,
        )];
    }
    Vec::new()
}

fn reddit_shorthand(token: &str, mods: &Modifiers) -> Option<Candidate> {
    let t = token.trim_start_matches('/').trim_end_matches('/');
    let (prefix, name) = t.split_once('/')?;
    let target = match prefix.to_ascii_lowercase().as_str() {
        "r" => RedditTarget::Subreddit {
            name: valid_subreddit(name)?.to_owned(),
        },
        "u" | "user" => RedditTarget::User {
            name: valid_reddit_user(name)?.to_owned(),
        },
        _ => return None,
    };
    Some(reddit(target, None, mods, Confidence::High))
}

/// A Reddit candidate (which won't resolve: Reddit is set aside), followed
/// for a subreddit by a guess at the Lemmy community of the same name.
fn with_lemmy_suggestion(reddit: Candidate, mods: &Modifiers) -> Vec<Candidate> {
    let guess = match &reddit.spec.config {
        ChannelConfig::Reddit(RedditConfig {
            target: RedditTarget::Subreddit { name },
            ..
        }) => lemmy_guess(name.split('+').next().unwrap_or(name), "lemmy.world", mods),
        _ => None,
    };
    std::iter::once(reddit).chain(guess).collect()
}

/// `!name@lemmy.world` as a [`Confidence::Guess`].
fn lemmy_guess(name: &str, instance: &str, mods: &Modifiers) -> Option<Candidate> {
    let name = name.to_ascii_lowercase();
    lemmy::is_name(&name).then(|| {
        lemmy_candidate(
            instance,
            LemmyTarget::Community { name },
            mods,
            Confidence::Guess,
        )
    })
}

fn lemmy_candidate(
    instance: &str,
    target: LemmyTarget,
    mods: &Modifiers,
    confidence: Confidence,
) -> Candidate {
    let instance = instance.to_ascii_lowercase();
    let target = match target {
        LemmyTarget::Community { name } => LemmyTarget::Community {
            name: name.to_ascii_lowercase(),
        },
        user => user,
    };
    let config = LemmyConfig {
        instance,
        target,
        sort: None,
        min_score: None,
        include_nsfw: false,
    };
    let label = match &config.target {
        LemmyTarget::Community { .. } => format!("Lemmy community {}", lemmy::address(&config)),
        LemmyTarget::User { .. } => format!("Lemmy user {}", lemmy::address(&config)),
    };
    cand(ChannelConfig::Lemmy(config), mods, label, confidence)
}

/// `!community@instance`, or a bare `!community` (guesses on big instances).
fn lemmy_bang(rest: &str, mods: &Modifiers) -> Vec<Candidate> {
    match rest.split_once('@') {
        Some((name, host)) if lemmy::is_name(name) && valid_host(host) => vec![lemmy_candidate(
            host,
            LemmyTarget::Community {
                name: name.to_owned(),
            },
            mods,
            Confidence::High,
        )],
        Some(_) => Vec::new(),
        None => lemmy::GUESS_INSTANCES
            .iter()
            .filter_map(|i| lemmy_guess(rest, i, mods))
            .collect(),
    }
}

fn reddit(
    target: RedditTarget,
    sort: Option<RedditSort>,
    mods: &Modifiers,
    confidence: Confidence,
) -> Candidate {
    let label = match &target {
        RedditTarget::Subreddit { name } => format!("Subreddit r/{name}"),
        RedditTarget::User { name } => format!("Reddit user u/{name}"),
    };
    cand(
        ChannelConfig::Reddit(
            RedditConfig {
                sort: sort.unwrap_or_default(),
                ..RedditConfig::subreddit("")
            }
            .with_target(target),
        ),
        mods,
        label,
        confidence,
    )
}

fn at_handle(rest: &str, mods: &Modifiers) -> Vec<Candidate> {
    // @user@instance
    if let Some((user, host)) = rest.split_once('@') {
        if !(is_username(user) && valid_host(host)) {
            return Vec::new();
        }
        // Known Lemmy servers have users, not Mastodon accounts. On other
        // servers, resolving a Mastodon account probes for Lemmy.
        if lemmy::is_known(&host.to_ascii_lowercase()) && lemmy::is_name(user) {
            return vec![lemmy_candidate(
                host,
                LemmyTarget::User {
                    name: user.to_owned(),
                },
                mods,
                Confidence::High,
            )];
        }
        return vec![mastodon_account(host, user, mods, Confidence::High)];
    }
    if rest.contains('.') {
        let lower = rest.to_ascii_lowercase();
        return if valid_host(&lower) {
            vec![bluesky_account(&lower, mods, Confidence::Medium)]
        } else {
            Vec::new()
        };
    }
    if is_youtube_handle(rest) {
        return vec![youtube_handle(rest, mods, Confidence::Medium)];
    }
    Vec::new()
}

fn hashtag(rest: &str, mods: &Modifiers) -> Vec<Candidate> {
    if let Some((tag, host)) = rest.split_once('@') {
        return if is_tag(tag) && valid_host(host) {
            vec![mastodon_tag(host, tag, mods, Confidence::High)]
        } else {
            Vec::new()
        };
    }
    if !is_tag(rest) {
        return Vec::new();
    }
    vec![
        cand(
            ChannelConfig::Bluesky(BlueskyConfig {
                target: BlueskyTarget::Hashtag {
                    tag: rest.to_owned(),
                },
                min_score: None,
            }),
            mods,
            format!("#{rest} on Bluesky"),
            Confidence::Low,
        ),
        mastodon_tag("mastodon.social", rest, mods, Confidence::Low),
    ]
}

// ---------------------------------------------------------------------------
// URLs

fn from_url(url: &Url, mods: &Modifiers) -> Vec<Candidate> {
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    let bare = host
        .trim_start_matches("www.")
        .trim_start_matches("m.")
        .to_owned();
    let segs: Vec<&str> = url
        .path_segments()
        .map(|s| s.filter(|p| !p.is_empty()).collect())
        .unwrap_or_default();

    let specific = match bare.as_str() {
        "reddit.com" | "old.reddit.com" | "new.reddit.com" | "np.reddit.com" => {
            reddit_url(&segs, mods)
                .into_iter()
                .flat_map(|c| with_lemmy_suggestion(c, mods))
                .collect()
        }
        "youtube.com" | "music.youtube.com" => youtube_url(url, &segs, mods),
        "instagram.com" => instagram_url(&segs),
        "tiktok.com" => tiktok_url(&segs),
        "github.com" => github_url(url, mods),
        "news.ycombinator.com" => hackernews_phrase(url.as_str()).into_iter().collect(),
        "bsky.app" => bluesky_url(url, &segs, mods),
        "letterboxd.com" => letterboxd_url(&segs),
        "podcasts.apple.com" | "itunes.apple.com" => apple_podcast_url(&segs),
        "open.spotify.com" => match segs.as_slice() {
            ["show", id, ..] | [_, "show", id, ..] if is_spotify_id(id) => vec![Candidate {
                spec: ChannelSpec::new(ChannelConfig::Podcast(PodcastConfig {
                    url: String::new(),
                    apple_id: None,
                    spotify_id: Some((*id).to_owned()),
                })),
                label: "Podcast from Spotify (found through its public listing)".into(),
                confidence: Confidence::High,
            }],
            _ => Vec::new(),
        },
        "apod.nasa.gov" => content_phrase("apod").unwrap_or_default(),
        "science.nasa.gov" if segs.first() == Some(&"apod") => {
            content_phrase("apod").unwrap_or_default()
        }
        "goodreads.com" => goodreads_url(&segs),
        h if h.ends_with(".wikipedia.org") => wikipedia_url(h, &segs),
        _ => platform_feed(url, &bare, &segs)
            .map(|(feed, label)| {
                vec![cand(
                    ChannelConfig::Rss(RssConfig { url: feed }),
                    mods,
                    label,
                    Confidence::High,
                )]
            })
            .unwrap_or_default(),
    };
    if !specific.is_empty() {
        return specific;
    }

    // Lemmy: certain on known instances; elsewhere `/c/` and `/feeds/`
    // paths are likely Lemmy (tried before the page), `/u/` less so.
    let known_lemmy = lemmy::is_known(&bare);
    let (lemmy_likely, lemmy_maybe) = lemmy_url(url, &bare, &segs, mods, known_lemmy);
    if known_lemmy && !(lemmy_likely.is_empty() && lemmy_maybe.is_empty()) {
        return lemmy_likely.into_iter().chain(lemmy_maybe).collect();
    }

    let mut out = Vec::new();
    if bare.ends_with(".bsky.social") {
        out.push(bluesky_account(&bare, mods, Confidence::Medium));
    }
    let known_masto = KNOWN_MASTODON.contains(&bare.as_str());
    let masto_conf = if known_masto {
        Confidence::High
    } else {
        Confidence::Medium
    };
    match segs.as_slice() {
        [user] if user.starts_with('@') && user.len() > 1 => {
            let user = user.trim_start_matches('@').trim_end_matches(".rss");
            if let Some((u, h)) = user.split_once('@') {
                if is_username(u) && valid_host(h) {
                    out.push(mastodon_account(h, u, mods, masto_conf));
                }
            } else if is_username(user) {
                out.push(mastodon_account(&host, user, mods, masto_conf));
            }
        }
        ["users", user] if is_username(user) => {
            out.push(mastodon_account(&host, user, mods, Confidence::Low));
        }
        ["tags", tag] => {
            let tag = tag.trim_end_matches(".rss");
            if is_tag(tag) {
                out.push(mastodon_tag(&host, tag, mods, masto_conf));
            }
        }
        _ => {}
    }
    if known_masto && !out.is_empty() {
        return out;
    }
    out.extend(lemmy_likely);
    out.push(cand(
        ChannelConfig::Rss(RssConfig {
            url: url.to_string(),
        }),
        mods,
        format!("Feed or site at {}", url),
        Confidence::Medium,
    ));
    out.extend(lemmy_maybe);
    out.push(cand(
        ChannelConfig::Website(WebsiteConfig {
            url: url.to_string(),
        }),
        mods,
        format!("Watch {} for new articles", url),
        Confidence::Low,
    ));
    out
}

/// Feed URLs of hosted blog platforms, known from the URL alone: Substack
/// (`/feed`), Medium (`/feed/@user`, `/feed/publication`, `sub.medium.com/feed`),
/// Blogger (`/feeds/posts/default`), Tumblr (`/rss`), WordPress.com (`/feed/`),
/// Ghost(Pro) (`/rss/`).
pub(crate) fn platform_feed(url: &Url, host: &str, segs: &[&str]) -> Option<(String, String)> {
    let origin = format!("{}://{}", url.scheme(), url.host_str()?);
    if host == "medium.com" {
        let first = segs.first()?;
        if matches!(
            *first,
            "feed" | "tag" | "search" | "m" | "me" | "plans" | "about"
        ) {
            return None;
        }
        return Some((
            format!("https://medium.com/feed/{first}"),
            format!("Medium {first}"),
        ));
    }
    let (path, platform) = if host.ends_with(".substack.com") {
        ("/feed", "Substack")
    } else if host.ends_with(".medium.com") {
        ("/feed", "Medium")
    } else if host.ends_with(".blogspot.com") {
        ("/feeds/posts/default", "Blogger")
    } else if host.ends_with(".tumblr.com") {
        ("/rss", "Tumblr")
    } else if host.ends_with(".wordpress.com") {
        ("/feed/", "WordPress.com")
    } else if host.ends_with(".ghost.io") {
        ("/rss/", "Ghost")
    } else {
        return None;
    };
    Some((
        format!("{origin}{path}"),
        format!("{platform} feed of {host}"),
    ))
}

/// Lemmy addresses: `/c/name`, `/c/name@other`, `/u/name`, and the RSS
/// feeds `/feeds/c/name.xml` and `/feeds/u/name.xml` (which become Lemmy
/// channels, with scores). Returns (likely, maybe) candidates.
fn lemmy_url(
    url: &Url,
    host: &str,
    segs: &[&str],
    mods: &Modifiers,
    known: bool,
) -> (Vec<Candidate>, Vec<Candidate>) {
    let target = |kind: &str, raw: &str| -> Option<(String, LemmyTarget)> {
        let (name, home) = match raw.split_once('@') {
            Some((n, h)) if valid_host(h) => (n, h.to_ascii_lowercase()),
            Some(_) => return None,
            None => (raw, host.to_owned()),
        };
        if !lemmy::is_name(name) {
            return None;
        }
        let name = name.to_owned();
        Some(match kind {
            "c" => (home, LemmyTarget::Community { name }),
            _ => (home, LemmyTarget::User { name }),
        })
    };
    let (kind, raw, feed) = match segs {
        [k @ ("c" | "u"), raw, ..] => (*k, *raw, false),
        ["feeds", k @ ("c" | "u"), file] if file.ends_with(".xml") => {
            (*k, file.trim_end_matches(".xml"), true)
        }
        _ => return (Vec::new(), Vec::new()),
    };
    let Some((instance, t)) = target(kind, raw) else {
        return (Vec::new(), Vec::new());
    };
    let mut c = lemmy_candidate(
        &instance,
        t,
        mods,
        if known {
            Confidence::High
        } else if kind == "c" || feed {
            Confidence::Medium
        } else {
            Confidence::Low
        },
    );
    // A feed's `?sort=` carries over unless the input named a sort.
    if feed
        && mods.sort.is_none()
        && let ChannelConfig::Lemmy(l) = &mut c.spec.config
        && let Some(sort) = url
            .query_pairs()
            .find(|(k, _)| k == "sort")
            .and_then(|(_, v)| lemmy_api_sort(&v))
    {
        l.sort = Some(sort);
    }
    if known || kind == "c" || feed {
        (vec![c], Vec::new())
    } else {
        (Vec::new(), vec![c])
    }
}

fn lemmy_api_sort(value: &str) -> Option<LemmySort> {
    [
        LemmySort::Hot,
        LemmySort::Active,
        LemmySort::New,
        LemmySort::TopDay,
        LemmySort::TopWeek,
        LemmySort::TopMonth,
    ]
    .into_iter()
    .find(|s| s.api_value().eq_ignore_ascii_case(value))
}

pub(crate) const KNOWN_MASTODON: &[&str] = &[
    "mastodon.social",
    "mastodon.online",
    "mas.to",
    "mstdn.social",
    "fosstodon.org",
    "hachyderm.io",
    "infosec.exchange",
    "techhub.social",
    "mastodon.world",
    "universeodon.com",
    "social.vivaldi.net",
    "mastodon.art",
    "sigmoid.social",
    "ioc.exchange",
    "aus.social",
    "chaos.social",
    "toot.community",
];

fn reddit_url(segs: &[&str], mods: &Modifiers) -> Vec<Candidate> {
    match segs {
        ["r", name, rest @ ..] => {
            let Some(name) = valid_subreddit(name) else {
                return Vec::new();
            };
            let (sort, conf) = match rest
                .first()
                .map(|s| s.trim_end_matches(".json").trim_end_matches(".rss"))
            {
                None | Some("") | Some(".json") | Some(".rss") => (None, Confidence::High),
                Some(s) => match reddit_sort(s) {
                    Some(sort) => (Some(sort), Confidence::High),
                    // A post or wiki page: the subreddit is still the best guess.
                    None => (None, Confidence::Medium),
                },
            };
            vec![reddit(
                RedditTarget::Subreddit {
                    name: name.to_owned(),
                },
                sort,
                mods,
                conf,
            )]
        }
        ["user" | "u", name, ..] => match valid_reddit_user(name) {
            Some(name) => vec![reddit(
                RedditTarget::User {
                    name: name.to_owned(),
                },
                None,
                mods,
                Confidence::High,
            )],
            None => Vec::new(),
        },
        _ => Vec::new(),
    }
}

fn youtube_url(url: &Url, segs: &[&str], mods: &Modifiers) -> Vec<Candidate> {
    let query = |k: &str| {
        url.query_pairs()
            .find(|(key, _)| key == k)
            .map(|(_, v)| v.into_owned())
    };
    let target = match segs {
        [h, ..] if h.starts_with('@') && is_youtube_handle(&h[1..]) => YoutubeTarget::Handle {
            handle: h[1..].to_owned(),
        },
        ["channel", id, ..] if is_youtube_channel_id(id) => YoutubeTarget::Channel {
            id: (*id).to_owned(),
        },
        [kind @ ("c" | "user"), name, ..] => YoutubeTarget::Custom {
            path: format!("{kind}/{name}"),
        },
        ["playlist"] | ["watch"] if query("list").is_some() => YoutubeTarget::Playlist {
            id: query("list").unwrap_or_default(),
        },
        ["feeds", "videos.xml"] => {
            if let Some(id) = query("channel_id") {
                YoutubeTarget::Channel { id }
            } else if let Some(id) = query("playlist_id") {
                YoutubeTarget::Playlist { id }
            } else {
                return Vec::new();
            }
        }
        _ => return Vec::new(),
    };
    let label = match &target {
        YoutubeTarget::Channel { id } => format!("YouTube channel {id}"),
        YoutubeTarget::Handle { handle } => format!("YouTube @{handle}"),
        YoutubeTarget::Custom { path } => format!("YouTube /{path}"),
        YoutubeTarget::Playlist { id } => format!("YouTube playlist {id}"),
    };
    vec![cand(
        ChannelConfig::Youtube(YoutubeConfig::new(target)),
        mods,
        label,
        Confidence::High,
    )]
}

fn youtube_handle(handle: &str, mods: &Modifiers, confidence: Confidence) -> Candidate {
    cand(
        ChannelConfig::Youtube(YoutubeConfig {
            target: YoutubeTarget::Handle {
                handle: handle.to_owned(),
            },
            include_shorts: true,
        }),
        mods,
        format!("YouTube @{handle}"),
        confidence,
    )
}

/// First path segments on github.com that aren't users or organisations.
const GITHUB_RESERVED: &[&str] = &[
    "about",
    "apps",
    "collections",
    "contact",
    "customer-stories",
    "enterprise",
    "events",
    "explore",
    "features",
    "login",
    "join",
    "marketplace",
    "new",
    "notifications",
    "orgs",
    "organizations",
    "pricing",
    "pulls",
    "issues",
    "search",
    "security",
    "settings",
    "site",
    "sponsors",
    "topics",
    "trending",
    "codespaces",
    "readme",
    "team",
];

fn github_url(url: &Url, mods: &Modifiers) -> Vec<Candidate> {
    let segs: Vec<&str> = url
        .path_segments()
        .map(|s| s.filter(|p| !p.is_empty()).collect())
        .unwrap_or_default();
    let (owner, repo, rest) = match segs.as_slice() {
        [owner, repo, rest @ ..] => (*owner, repo.trim_end_matches(".git"), rest),
        _ => return Vec::new(),
    };
    if GITHUB_RESERVED.contains(&owner.to_ascii_lowercase().as_str())
        || !is_github_owner(owner)
        || !is_github_repo(repo)
    {
        return Vec::new();
    }
    let strip = |s: &str| s.trim_end_matches(".atom").to_owned();
    let high = Confidence::High;
    match rest {
        [] => vec![
            github(owner, repo, GithubTrack::Releases, mods, high),
            github(owner, repo, GithubTrack::Tags, mods, Confidence::Medium),
            github(
                owner,
                repo,
                GithubTrack::Commits { branch: None },
                mods,
                Confidence::Medium,
            ),
        ],
        [r, ..] if r.starts_with("releases") => {
            vec![github(owner, repo, GithubTrack::Releases, mods, high)]
        }
        [t, ..] if t.starts_with("tags") => {
            vec![github(owner, repo, GithubTrack::Tags, mods, high)]
        }
        [c] if c.starts_with("commits") => {
            vec![github(
                owner,
                repo,
                GithubTrack::Commits { branch: None },
                mods,
                high,
            )]
        }
        ["commits", branch @ ..] | ["tree", branch @ ..] => {
            let branch = strip(&branch.join("/"));
            vec![
                github(
                    owner,
                    repo,
                    GithubTrack::Commits {
                        branch: Some(branch),
                    },
                    mods,
                    high,
                ),
                github(owner, repo, GithubTrack::Releases, mods, Confidence::Low),
            ]
        }
        _ => vec![
            github(owner, repo, GithubTrack::Releases, mods, Confidence::Medium),
            github(
                owner,
                repo,
                GithubTrack::Commits { branch: None },
                mods,
                Confidence::Low,
            ),
        ],
    }
}

fn github(
    owner: &str,
    repo: &str,
    track: GithubTrack,
    mods: &Modifiers,
    confidence: Confidence,
) -> Candidate {
    let what = match &track {
        GithubTrack::Releases => "Releases of".to_owned(),
        GithubTrack::Tags => "Tags of".to_owned(),
        GithubTrack::Commits { branch: None } => "Commits to".to_owned(),
        GithubTrack::Commits { branch: Some(b) } => format!("Commits on {b} of"),
    };
    cand(
        ChannelConfig::Github(GithubConfig {
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            track,
        }),
        mods,
        format!("{what} {owner}/{repo}"),
        confidence,
    )
}

fn bluesky_url(url: &Url, segs: &[&str], mods: &Modifiers) -> Vec<Candidate> {
    match segs {
        ["profile", actor, kind @ ("feed" | "lists"), rkey, ..]
            if !rkey.is_empty()
                && rkey
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') =>
        {
            let actor = actor.trim_start_matches('@');
            let (target, label) = if *kind == "feed" {
                (
                    BlueskyTarget::Feed {
                        uri: format!("at://{actor}/app.bsky.feed.generator/{rkey}"),
                        name: None,
                    },
                    format!("Bluesky feed “{rkey}” by @{actor}"),
                )
            } else {
                (
                    BlueskyTarget::List {
                        uri: format!("at://{actor}/app.bsky.graph.list/{rkey}"),
                        name: None,
                    },
                    format!("Bluesky list by @{actor}"),
                )
            };
            vec![cand(
                ChannelConfig::Bluesky(BlueskyConfig {
                    target,
                    min_score: None,
                }),
                mods,
                label,
                Confidence::High,
            )]
        }
        ["profile", actor, ..] => vec![bluesky_account(actor, mods, Confidence::High)],
        ["hashtag", tag, ..] if is_tag(tag) => vec![cand(
            ChannelConfig::Bluesky(BlueskyConfig {
                target: BlueskyTarget::Hashtag {
                    tag: (*tag).to_owned(),
                },
                min_score: None,
            }),
            mods,
            format!("#{tag} on Bluesky"),
            Confidence::High,
        )],
        ["search"] => url
            .query_pairs()
            .find(|(k, _)| k == "q")
            .and_then(|(_, q)| q.strip_prefix('#').map(str::to_owned))
            .filter(|t| is_tag(t))
            .map(|t| hashtag(&t, mods).into_iter().take(1).collect())
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// `letterboxd.com/{user}` and anything under it but films and lists of
/// the whole site.
fn letterboxd_url(segs: &[&str]) -> Vec<Candidate> {
    const SITE: &[&str] = &[
        "film",
        "films",
        "list",
        "lists",
        "members",
        "journal",
        "search",
        "settings",
        "activity",
        "pro",
        "about",
        "welcome",
        "sign-in",
        "create-account",
        "tag",
        "director",
        "actor",
        "studio",
        "showdown",
        "year-in-review",
        "apps",
        "legal",
        "contact",
    ];
    match segs.first() {
        Some(user) if !SITE.contains(user) && crate::reviews::is_letterboxd_name(user) => {
            content_phrase(&format!("letterboxd:{user}")).unwrap_or_default()
        }
        _ => Vec::new(),
    }
}

/// `podcasts.apple.com/{cc}/podcast/{slug}/id{n}`.
fn apple_podcast_url(segs: &[&str]) -> Vec<Candidate> {
    let Some(id) = segs
        .iter()
        .find_map(|s| s.strip_prefix("id"))
        .filter(|id| !id.is_empty() && id.len() <= 15 && id.bytes().all(|b| b.is_ascii_digit()))
    else {
        return Vec::new();
    };
    let title = segs
        .iter()
        .position(|s| *s == "podcast")
        .and_then(|i| segs.get(i + 1))
        .filter(|s| !s.starts_with("id"))
        .map(|slug| slug.replace('-', " "));
    let mut spec = ChannelSpec::new(ChannelConfig::Podcast(PodcastConfig {
        url: String::new(),
        apple_id: Some(id.to_owned()),
        spotify_id: None,
    }));
    spec.title = title.clone();
    vec![Candidate {
        spec,
        label: match title {
            Some(t) => format!("Podcast: {t}"),
            None => format!("Apple Podcasts show {id}"),
        },
        confidence: Confidence::High,
    }]
}

fn is_spotify_id(s: &str) -> bool {
    (16..=30).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// `goodreads.com/user/show/{id}-name`, `/review/list/{id}`: recognised
/// so the add box can say Goodreads closed its feeds.
fn goodreads_url(segs: &[&str]) -> Vec<Candidate> {
    let id = match segs {
        ["user", "show", id, ..] | ["review", "list", id, ..] | ["review", "list_rss", id, ..] => {
            id
        }
        _ => return Vec::new(),
    };
    let id: String = id.chars().take_while(char::is_ascii_digit).collect();
    if id.is_empty() {
        return Vec::new();
    }
    vec![Candidate {
        spec: ChannelSpec::new(ChannelConfig::Goodreads(GoodreadsConfig {
            user_id: id.clone(),
            shelf: None,
        })),
        label: format!("Goodreads shelves of user {id}"),
        confidence: Confidence::High,
    }]
}

/// `{lang}.wikipedia.org/wiki/{Title}`: watch the article (the main page:
/// the daily features).
fn wikipedia_url(host: &str, segs: &[&str]) -> Vec<Candidate> {
    let lang = host
        .trim_end_matches(".wikipedia.org")
        .trim_end_matches(".m");
    if lang.is_empty() || !lang.chars().all(|c| c.is_ascii_lowercase() || c == '-') {
        return Vec::new();
    }
    let title = match segs {
        ["wiki", title, ..] => percent_decode(title),
        _ => return content_phrase(&format!("wikipedia:{lang}")).unwrap_or_default(),
    };
    if title.contains(':') && !title.starts_with("Main_Page") {
        // Special:, Talk:, File: pages aren't articles.
        let ns = title.split(':').next().unwrap_or("");
        if matches!(
            ns,
            "Special"
                | "Talk"
                | "User"
                | "User_talk"
                | "Wikipedia"
                | "File"
                | "Help"
                | "Category"
                | "Portal"
                | "Template"
        ) {
            return Vec::new();
        }
    }
    if title == "Main_Page" {
        return content_phrase(&format!("wikipedia:{lang}")).unwrap_or_default();
    }
    let config = WikipediaConfig {
        lang: lang.to_owned(),
        target: WikipediaTarget::Article {
            title: title.clone(),
            min_bytes: None,
        },
    };
    let mut spec = ChannelSpec::new(ChannelConfig::Wikipedia(config.clone()));
    spec.title = Some(crate::wikipedia::title(&config));
    vec![Candidate {
        spec,
        label: format!(
            "Watch the Wikipedia article {} for substantive edits",
            title.replace('_', " ")
        ),
        confidence: Confidence::High,
    }]
}

fn percent_decode(s: &str) -> String {
    url::form_urlencoded::parse(format!("x={}", s.replace('+', "%2B")).as_bytes())
        .next()
        .map(|(_, v)| v.into_owned())
        .unwrap_or_else(|| s.to_owned())
}

fn bluesky_account(actor: &str, mods: &Modifiers, confidence: Confidence) -> Candidate {
    let actor = actor.trim_start_matches('@');
    cand(
        ChannelConfig::Bluesky(BlueskyConfig {
            target: BlueskyTarget::Account {
                actor: actor.to_owned(),
                handle: None,
            },
            min_score: None,
        }),
        mods,
        format!("Bluesky @{actor}"),
        confidence,
    )
}

fn mastodon_account(host: &str, user: &str, mods: &Modifiers, confidence: Confidence) -> Candidate {
    let host = host.to_ascii_lowercase();
    cand(
        ChannelConfig::Mastodon(MastodonConfig {
            instance: host.clone(),
            target: MastodonTarget::Account {
                username: user.to_owned(),
                id: None,
            },
            min_score: None,
        }),
        mods,
        format!("Mastodon @{user}@{host}"),
        confidence,
    )
}

fn mastodon_tag(host: &str, tag: &str, mods: &Modifiers, confidence: Confidence) -> Candidate {
    let host = host.to_ascii_lowercase();
    cand(
        ChannelConfig::Mastodon(MastodonConfig {
            instance: host.clone(),
            target: MastodonTarget::Hashtag {
                tag: tag.to_owned(),
            },
            min_score: None,
        }),
        mods,
        format!("#{tag} on {host}"),
        confidence,
    )
}

// ---------------------------------------------------------------------------
// Bare names

fn name_guesses(name: &str, mods: &Modifiers) -> Vec<Candidate> {
    let words: Vec<&str> = name.split_whitespace().collect();
    if words.is_empty()
        || words.len() > 6
        || !words.iter().all(|w| {
            w.chars()
                .all(|c| c.is_alphanumeric() || "-_'&.".contains(c))
        })
    {
        return Vec::new();
    }
    let mut out = Vec::new();
    if words.len() == 1
        && words[0].len() >= 3
        && let Some(guess) = lemmy_guess(words[0], "lemmy.world", mods)
    {
        out.push(guess);
    }
    let squashed: String = words
        .concat()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect::<String>()
        .to_ascii_lowercase();
    if squashed.len() >= 2 && !squashed.starts_with('-') {
        let url = format!("https://{squashed}.com/");
        out.push(cand(
            ChannelConfig::Rss(RssConfig { url: url.clone() }),
            mods,
            format!("Site at {url}"),
            Confidence::Guess,
        ));
    }
    out
}

// ---------------------------------------------------------------------------
// Validation helpers

fn valid_subreddit(name: &str) -> Option<&str> {
    let ok = (2..=80).contains(&name.len())
        && name.split('+').all(|p| {
            (2..=21).contains(&p.len()) && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        });
    ok.then_some(name)
}

fn valid_reddit_user(name: &str) -> Option<&str> {
    let ok = (3..=20).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    ok.then_some(name)
}

fn is_username(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-')
}

fn is_tag(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 100
        && s.chars().all(|c| c.is_alphanumeric() || c == '_')
        && !s.chars().all(|c| c.is_ascii_digit())
}

fn is_youtube_handle(s: &str) -> bool {
    (3..=30).contains(&s.len())
        && s.chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '-' || c == '.')
}

fn is_youtube_channel_id(s: &str) -> bool {
    s.len() == 24
        && s.starts_with("UC")
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn is_github_owner(s: &str) -> bool {
    (1..=39).contains(&s.len())
        && !s.starts_with('-')
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

fn is_github_repo(s: &str) -> bool {
    (1..=100).contains(&s.len())
        && s != "."
        && s != ".."
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
}

/// A dotted host name with an alphabetic TLD.
pub(crate) fn valid_host(s: &str) -> bool {
    let s = s.trim_end_matches('.');
    let labels: Vec<&str> = s.split('.').collect();
    labels.len() >= 2
        && labels.iter().all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
        && labels
            .last()
            .is_some_and(|tld| tld.len() >= 2 && tld.chars().all(|c| c.is_ascii_alphabetic()))
}

fn dedupe(candidates: Vec<Candidate>) -> Vec<Candidate> {
    let mut out: Vec<Candidate> = Vec::with_capacity(candidates.len());
    for c in candidates {
        if out.iter().all(|o| o.spec.config != c.spec.config) {
            out.push(c);
        }
    }
    out
}

/// Maps a feed URL found in a directory to the most specific candidate:
/// YouTube, GitHub, Reddit and Mastodon feeds become their own kinds.
pub(crate) fn from_feed_url(feed_url: &str) -> Option<Candidate> {
    let url = Url::parse(feed_url).ok()?;
    let host = url
        .host_str()?
        .trim_start_matches("www.")
        .to_ascii_lowercase();
    let mods = Modifiers::default();
    // Old YouTube Data API feeds: gdata.youtube.com/feeds/base/users/NAME/uploads
    if host == "gdata.youtube.com" {
        let segs: Vec<&str> = url.path_segments()?.collect();
        if let ["feeds", _, "users", name, ..] = segs.as_slice() {
            return Some(cand(
                ChannelConfig::Youtube(YoutubeConfig {
                    target: YoutubeTarget::Custom {
                        path: format!("user/{name}"),
                    },
                    include_shorts: true,
                }),
                &mods,
                format!("YouTube /user/{name}"),
                Confidence::High,
            ));
        }
        return None;
    }
    let mut found = from_url(&url, &mods);
    let first = found.first()?;
    if matches!(first.spec.config, ChannelConfig::Website(_)) {
        return None;
    }
    if host == "reddit.com"
        || host == "youtube.com"
        || host == "github.com"
        || matches!(first.spec.config, ChannelConfig::Lemmy(_))
    {
        return Some(found.swap_remove(0));
    }
    // Everything else: the feed URL itself.
    Some(cand(
        ChannelConfig::Rss(RssConfig {
            url: feed_url.to_owned(),
        }),
        &mods,
        format!("Feed {feed_url}"),
        Confidence::High,
    ))
}
