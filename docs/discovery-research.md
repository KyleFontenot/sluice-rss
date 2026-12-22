# Feed discovery research for Sluice + Tailrace

Researched 2026-12-22. Every endpoint marked **[verified]** was called with curl on that date from a Linux host, with no key, and returned real data. Anything not marked that way comes from docs or secondary sources, and its URL is cited.

---

## 1. Discovery features across apps

Legend: ✓ = yes, ~ = partial/paid tier, ✗ = no, ? = could not confirm.

| App | Search by name/topic | Topic browsing / curated bundles | Related / "more like this" | Preview before subscribe | Frequency / popularity shown | Non-RSS sources | Sites without RSS | Search→feed ("monitoring") |
|---|---|---|---|---|---|---|---|---|
| **Feedly** | ✓ global index (title, URL, #topic) | ✓ topics, industry bundles | ✓ `/recommendations/.../related` | ✓ | ✓ subscribers + "velocity" (posts/week) | YouTube, newsletters (email), Reddit, Google News | ~ (Pro+) | ✓ AI Feeds / Leo (paid) |
| **Inoreader** | ✓ (catalog; global article search Pro) | ✓ Discover by topic + podcasts, language filter | ~ | ✓ | ✓ | YouTube, Google News, podcasts, social | ✓ "Web feeds" (pick page elements; Pro) | ✓ Monitoring feeds (Pro); 2026: "Mentions" |
| **NewsBlur** | ✓ Elasticsearch fuzzy + semantic + autocomplete | ✓ 8 tabs: Search, Web Feed, Popular, YouTube (2k), Reddit (6k subs/47 cats), Newsletters, Podcasts, Google News | ✓ "Discover Sites" infinite related list on every feed/folder | ✓ **Try** button shows real stories | ✓ subscriber counts, freshness, trending (velocity + engagement) | YouTube, Reddit, newsletters, podcasts, Google News | ✓ Web Feed tab | ~ (Google News presets) |
| **Feedbin** | ✓ keyword search on title/author/description (Jul 2025); available in the API too | ✗ | ✗ | ✓ | ? | YouTube (paste URL), newsletters (per-user email), Pages (save URL), X/Mastodon | ✗ | ✗ |
| **Reeder (2024+)** | ~ source-type pickers | ✗ | ✗ | ✓ | ✗ | YouTube, Reddit, Mastodon, Bluesky, podcasts, Micro.blog, comics, Flickr | ✗ | ✗ |
| **Lire** | ✗ (URL / subscribe button) | ✗ | ✓ **Discover** = feeds *built from your own subscriptions*: "Hot Links" (links many of your feeds cite) and "Linked List" | ✓ | ✗ | via sync services | full-text extraction only | ✗ |
| **Readwise Reader** | ✗ | ✗ | ✓ **"Suggested" tab**: every feed found on documents you saved, subscribe in bulk | ✓ | ✗ | newsletters (@feed.readwise.io), X digests | ✗ | ✗ |
| **Folo (Follow)** | ✓ URL/keyword + RSSHub route search | ✓ Discover, public user-made Lists | ~ | ✓ (RSS tab preview) | ✓ (popular-on-Folo flags in RSSHub docs) | anything RSSHub covers (thousands of routes) | ✓ via RSSHub | ✗ |
| **Miniflux** | ✗ (URL autodiscovery incl. YouTube channel/playlist pages) | ✗ | ✗ | ✗ | ✗ | YouTube via URL | ~ CSS scraper rules for *article content* only | ✗ (regex keep/block rules) |
| **FreshRSS** | ✗ | ✗ | ✗ | ✗ | ✗ | — | ✓ "HTML + XPath" and JSON+dot-notation feed sources, plus a community repo of site recipes | ✗ (but filters/search-as-user-query) |
| **Tiny Tiny RSS** | ✗ | ✗ | ✗ | ✗ | ✗ | via plugins | via plugins | ~ (filters) |
| **NetNewsWire / Unread / Fluent / Feeder / Capy / Old Reader** | ✗ or minimal (URL + autodiscovery; NNW, Feeder and Unread ship default feed lists) | ✗ | ✗ | ✗ | ✗ | — | ✗ | ✗ |
| **RSSHub Radar** (extension) | — | — | — | — | — | detects RSSHub routes for the current page | ✓ rule-based | — |

Sources: Feedly search/related endpoints [verified, below]; Feedly topics/Leo ([blog](https://blog.feedly.com/leo-discovery/), [docs](https://docs.feedly.com/)); Inoreader ([discover](https://www.inoreader.com/blog/2020/10/discover-relevant-content-with-inoreader.html), [2025 global search](https://www.inoreader.com/blog/2025/03/discover-quality-content-with-our-new-global-search-update.html), [2026 mentions/search](https://alternativeto.net/news/2026/9/inoreader-introduces-mentions-a-redesigned-search-and-smarter-monitoring-feeds/), [monitoring feeds](https://alternativeto.net/news/2024/1/inoreader-unveils-new-monitoring-feeds-feature-for-enhanced-content-organization)); NewsBlur ([Add + Discover Sites, Mar 2026](https://blog.newsblur.com/2026/03/04/add-and-discover-sites/)); Feedbin ([feed search](https://api.feedbin.com/blog/2025/07/29/feed-search/), [subscribe help](https://feedbin.com/help/how-to-subscribe/), [YouTube](https://api.feedbin.com/blog/2021/01/21/youtube-embeds/)); Reeder ([TechCrunch](https://techcrunch.com/2024/09/23/the-new-reeder-app-is-built-for-rss-youtube-reddit-mastodon-and-more), [MacStories](https://www.macstories.net/reviews/reeder-a-new-approach-to-following-feeds/)); Lire ([MacStories](https://www.macstories.net/reviews/lire-brings-its-highly-customizable-rss-reading-style-to-an-all-new-ipad-design-and-widgets/), [App Store](https://apps.apple.com/us/app/lire-rss-reader/id1531976425)); Readwise ([Feed FAQ](https://docs.readwise.io/reader/docs/faqs/feed), [newsletters](https://docs.readwise.io/reader/docs/faqs/email-newsletters)); Folo ([GitHub](https://github.com/RSSNext/Folo)); Miniflux ([rules](https://miniflux.app/docs/rules.html)); FreshRSS ([website scraping](https://freshrss.github.io/FreshRSS/en/users/11_website_scraping.html)); RSSHub Radar ([README](https://github.com/DIYgod/RSSHub-Radar)). I could not find docs for the rows marked "minimal" (NNW, Unread, Fluent, Feeder, Capy, Old Reader). The common pattern in those apps is paste a URL, then autodiscovery, so treat that row as low-confidence.

**Takeaways.** Discovery in this market comes in three tiers:
1. **Global index** (Feedly, Inoreader, NewsBlur, Feedbin, Folo). These rely on a large multi-user subscriber base, which a self-hosted single-user server doesn't have.
2. **Curated, categorized catalog with Try** (NewsBlur's 2026 redesign is the best current example). Sluice can do all of this.
3. **Personal-graph discovery**, mined from what you already read (Lire Hot Links, Readwise Suggested, NewsBlur related). Single-user and self-hosted setups lose nothing here, so this is where Sluice can beat the big services.

---

## 2. Ideas worth adopting, ranked by value per effort

Rough effort estimates assume the existing autodiscovery, catalog, and recognizers.

1. **Universal "Add" box with a live candidate list (Lire-style, extended).** One input that accepts a URL, a bare name, `r/x`, `@handle@instance`, `@x.bsky.social`, `owner/repo`, `#tag`, or free text. It returns a typed candidate list as you type:
   - recognizer hits
   - catalog matches
   - autodiscovered feeds
   - platform conventions guessed from the domain (Substack `/feed`, Medium `/feed/@user`, Ghost `/rss/`, WordPress `/feed/` and `/category/x/feed/`, Blogger `/feeds/posts/default`, Tumblr `/rss`, Hashnode `/rss.xml`, Bear `/feed/`)
   - an optional "search the web" row (items 8 and 9).

   *Effort: low.* Most of the parts exist. *Value: highest.*
2. **Preview card before subscribe (NewsBlur "Try").** Fetch once and show title, icon, the last 5 items, **posts/week computed from item dates**, the date of the last post, whether the feed is full-text or a summary, and a ⚠ for dead feeds (no post in 12 months, or HTTP errors). Include a "weight" slider so the user can add the channel straight into a Feed. *Effort: low. Value: very high.* It also guards against dead or spam feeds coming from every other source.
3. **Hot Links / "sources your feeds cite" (Lire Discover + Readwise Suggested).** Run a background job over ingested items:
   - Extract outbound links.
   - Count domains cited by ≥2 distinct channels in the last N days.
   - Autodiscover feeds on those domains.
   - Show "Cited by 4 of your channels · ~3 posts/week · Preview."

   A "Hot Links" virtual channel (most-cited URLs this week) comes almost free from the same data. *Effort: medium. Value: very high.* It's private, fully local, and gets better the more you read.
4. **Subscribe to a site's blogroll, and walk blogrolls for "related".** Detect `<link rel="blogroll" href="…opml">`; [verified] on danq.me. Also check `/.well-known/recommendations.opml` and the `<source:blogroll>` element in RSS (both used by the [Blogroll Network](https://blogroll-network.alexsci.com/), 2,225 feeds, recrawled weekly, and by [FeedLand](https://github.com/scripting/feedlandBlogrollToolkit)). Then:
   - (a) In the preview: "This blog recommends 23 feeds → browse / add all into a new Feed."
   - (b) "Related channels" = feeds that appear in the blogrolls of ≥2 channels you follow. This is co-subscription computed from public data, with no central server.

   *Effort: low–medium. Value: high*, and it rewards the indie-web ethos.
5. **People you follow have blogs.** For Mastodon channels, read the account `fields`. These carry `rel=me` links with a `verified_at` timestamp [verified via `/api/v1/accounts/lookup`]. Autodiscover feeds on those sites. For Bluesky, a custom-domain handle (e.g. `simonwillison.net`) usually *is* the person's site [verified via `getProfile`]. Optional: import the user's following list (Mastodon `GET /api/v1/accounts/:id/following`, Bluesky `app.bsky.graph.getFollows`, both public) and offer "37 people you follow publish a blog/feed." *Effort: medium. Value: high.*
6. **Topic starter packs → a ready-made Feed.** The catalog already has topics, so ship "packs" (5–15 channels with suggested weights) that create a Sluice **Feed** in one tap. Mix in other sources:
   - Kagi Small Web lists (blogs + YouTube + comics, MIT)
   - awesome-rss-feeds OPMLs (CC0)
   - **Bluesky starter packs** [verified: `searchStarterPacks` and `getStarterPack` are public]. You can turn a Bluesky starter pack into a Sluice Feed of Bluesky channels, plus the blogs of its members via item 5.

   *Effort: low. Value: high.* This maps directly onto the Feed = weighted mix model.
7. **Keyword / "monitoring" channels from free search feeds.** Make these a Channel type with a query-builder UI:
   - Google News RSS search
   - Bing News RSS
   - hnrss.org keyword + points
   - Mastodon tag RSS
   - Lobsters tag RSS
   - arXiv category RSS / arXiv API query
   - Stack Overflow tag feeds
   - GitHub releases

   This is Inoreader's paid "monitoring feeds" for free. Show the preview (item 2) so users see the volume before adding. *Effort: low. Value: high.*
8. **Federated name search across free directories (opt-in "search the web").** When catalog and recognizers miss, fan out to keyless sources and merge results, labeled by source:
   - iTunes Search (podcasts)
   - Bluesky `searchActors` and starter packs
   - Mastodon `/api/v2/search` on the user's instance
   - Wikidata P1019 "web feed URL" (official feeds of organizations, CC0)
   - the HN Algolia API (sites that do well on HN)

   Send the query only. Never send the subscription list. *Effort: medium. Value: medium-high.*
9. **Rule-based feeds for sites without RSS (RSSHub/FreshRSS style).** Two layers:
   - (a) Bundle a small JSON rules file. Each rule maps a URL pattern to a builder (CSS selectors for item, title, link, date). Users can write their own rules with an "inspect & pick" UI, like Inoreader Web Feeds and the FreshRSS XPath recipe repo.
   - (b) Optionally point at a **user-run RSSHub instance**. Use its radar rules to say "RSSHub can make a feed for this page." Don't use rsshub.app: it is Cloudflare-challenged [verified 403] and asks people to self-host.

   *Effort: medium-high. Value: medium.*
10. **Newsletters → channels via built-in email ingest (Feedbin/Readwise/Kill the Newsletter pattern).** Give each user a random address per newsletter and turn each sender into a Channel. [Kill the Newsletter](https://kill-the-newsletter.com/) is open source and self-hostable, so the user can point at their own instance instead. *Effort: medium–high* (needs SMTP/MX). *Value: high for newsletter readers.*
11. **"Feeds hiding in plain sight" cheat-sheet in the Add UI.** Templates that recognizers can generate:
   - Letterboxd `/{user}/rss/` [verified]
   - Goodreads shelf RSS (needs the numeric user ID; the URL I tested 404'd)
   - GitHub `{user}.atom`, `releases.atom`, `tags.atom` [verified]
   - GitLab `/-/tags?format=atom` and `{project}.atom` [verified]
   - YouTube playlist `?playlist_id=` [verified]
   - Medium tags `/feed/tag/x`
   - Mastodon `/@user.rss` and `/tags/x.rss` [verified]
   - Bluesky `/profile/{handle}/rss` [verified]
   - Stack Overflow tags [verified]
   - arXiv [verified]

   *Effort: low. Value: medium.*
12. **Re-discovery / health.** Flag channels that are dead (no posts for 6–12 months, repeated 4xx/5xx, or a 301 to a new feed), and suggest the replacement feed found on the same site. Not glamorous, but it keeps a curated catalog honest. *Effort: low.*

Lower value or skip for now:
- **AI topic feeds (Feedly Leo).** Expensive and off-ethos. Plain keyword plus "Hot Links" gets most of the value.
- **Follower and subscriber counts.** A single-user server has no data for them. If you want a popularity signal, use the catalog's posts/week and "cited by N of your channels."

---

## 3. Free data sources and APIs

All of these were checked on 2026-12-22. "Keyless" means no key or account is needed.

### Directories and lists you can bundle or sync into the catalog (best: no runtime third-party calls)
| Source | Endpoint | Status | License / terms |
|---|---|---|---|
| Kagi Small Web (blogs) | `https://raw.githubusercontent.com/kagisearch/smallweb/main/smallweb.txt`; OPML `https://kagi.com/smallweb/opml`; Atom `https://kagi.com/api/v1/smallweb/feed` | [verified] | Repo is MIT ([README](https://github.com/kagisearch/smallweb)). Curated: personal, English, post within 12 months, no AI spam |
| Kagi Small YouTube / comics | `.../smallweb/main/smallyt.txt`, `smallcomic.txt` | [verified] | MIT. Channels with fewer than 100k subscribers that post at most twice a week |
| awesome-rss-feeds | `github.com/plenaryapp/awesome-rss-feeds` (OPMLs per category and country) | [verified] | **CC0** |
| blogs.hn (HN users' blogs) | `https://blogs.hn/blogs.hn.opml` | [verified] link | check repo license before bundling |
| ooh.directory | Recently added: `https://ooh.directory/feeds/recently-added.xml` | homepage [verified]; FAQ page 403s bots | No API. Browse by hand / link out; don't scrape |
| Blogroll Network | `https://blogroll-network.alexsci.com/` (+ GitHub repo) | [verified] up | Open project; good seed list of blogroll-publishing sites |
| Podcast Index full DB | `https://public.podcastindex.org/podcastindex_feeds.db.tgz` (≈1.86 GB SQLite) | [verified] 200 | Free, open dataset. Too big to bundle; possible optional import |
| Wikidata | SPARQL `https://query.wikidata.org/sparql?format=json&query=…` with `wdt:P1019` (web feed URL); also P2397 (YouTube channel ID), P4033 (Mastodon address), P3984 (subreddit), P856 (official website) | [verified] | CC0. Set a descriptive User-Agent; 60 s query timeout |
| ooh / indieblog.page / blogroll.org | `https://blogroll.org/feed/` (firehose RSS), `https://indieblog.page/` (random-blog feeds) | [verified] | Fine as subscribable channels |

### Runtime lookup APIs (query only; make them opt-in)
| Purpose | Endpoint | Status | Limits / terms |
|---|---|---|---|
| Podcasts by name | `https://itunes.apple.com/search?term=Q&entity=podcast&limit=25` (returns `feedUrl`) | [verified] keyless | About 20 calls/min per IP ([Apple](https://performance-partners.apple.com/resources/documentation/itunes-store-web-service-search-api/)) |
| Podcasts (open) | `https://api.podcastindex.org/api/1.0/search/byterm?q=` | [verified] returns 401 without a key | **Free key, signup needed**, signed headers ([docs](https://podcastindex-org.github.io/docs-api/)). Each user would supply their own key |
| Bluesky people | `https://public.api.bsky.app/xrpc/app.bsky.actor.searchActors?q=` | [verified] keyless | Public AppView |
| Bluesky starter packs | `.../app.bsky.graph.searchStarterPacks?q=`, `getStarterPack?starterPack=at://…`, then `getList` for members | [verified] | Public; private packs are hidden |
| Bluesky profile RSS | `https://bsky.app/profile/{handle or did}/rss` | [verified] | — |
| Mastodon accounts / tags | `https://{instance}/api/v2/search?q=&type=accounts` (keyless on mastodon.social; `/api/v1/accounts/search` returned **401**); `/api/v1/directory?local=true`; `/api/v1/accounts/lookup?acct=` (fields incl. verified links); `/@user.rss`; `/tags/{tag}.rss` | [verified] | Depends on the instance; some instances require auth for search. Respect `discoverable`/`indexable` flags |
| HN | `https://hn.algolia.com/api/v1/search?query=&tags=story\|show_hn&numericFilters=points%3E100` (URL-encode `>`); `https://hnrss.org/newest?q=X&points=50`, `/show`, `/best` | [verified] | Algolia: free, no key. hnrss is a community service, so be polite |
| Google News search feed | `https://news.google.com/rss/search?q=Q&hl=en-US&gl=US&ceid=US:en` | [verified] | Unofficial-ish. Google News terms allow **personal, non-commercial** display ([terms](https://www.google.com/intl/en_us/terms_google_news.html)). Fine for one user; don't redistribute |
| Bing News search feed | `https://www.bing.com/news/search?q=Q&format=rss` | [verified] works | Undocumented. Treat as best-effort and personal-use only |
| arXiv | `https://rss.arxiv.org/rss/cs.PL`; `https://export.arxiv.org/api/query?search_query=all:X` | [verified] | arXiv asks for ≤1 request every 3 s on the API |
| Lobsters / Stack Overflow | `https://lobste.rs/t/{tag}.rss`; `https://stackoverflow.com/feeds/tag?tagnames=X&sort=newest` | [verified] | — |
| GitHub / GitLab | `github.com/{user}.atom`, `/{o}/{r}/releases.atom`, `/tags.atom`; `gitlab.com/{p}.atom`, `/-/tags?format=atom` | [verified] | Note: `github.com/rust-lang/rust/commits/master.atom` 404'd; branch-commit feeds are unreliable for big repos |
| YouTube | `https://www.youtube.com/feeds/videos.xml?channel_id=` / `?playlist_id=` | [verified] | **No keyless search.** Resolve `@handle` by fetching the page and reading `<link rel="alternate" type="application/rss+xml">` [verified]. Don't regex `"channelId"`: the page contains other channels' IDs. Search needs the YouTube Data API (a key) |
| Feed finder | `https://feedsearch.dev/api/v1/search?url=` | [verified] up | Free. Its top result for simonwillison.net was an unrelated iNaturalist feed. Sluice's own autodiscovery is better; skip it |
| Feedly | `https://cloud.feedly.com/v3/search/feeds?query=` and `/v3/recommendations/feeds/{feedId}/related` | [verified] keyless, very rich (subscribers, velocity, topics) | **Avoid / not ToS-safe.** The [API terms](https://docs.feedly.com/reference/feedly-api-terms-of-service) bind even keyless APIs: no "mass import or export … without explicit permission" (D.1), "agree to not compete" with search (D.2), and roughly 20 searches per user per hour. It is also a privacy leak to a commercial company. At most, offer it as an explicit per-query opt-in, and never bulk-harvest |
| Reddit | `https://www.reddit.com/r/{sub}/.rss` | [verified] **429/403 from this host**; `search.rss` and `subreddits/search.json` → 404/403 | Reddit throttles unauthenticated traffic hard, and its Data API needs OAuth plus registration. For subreddit *discovery*, rely on a curated catalog (NewsBlur curates about 6k subreddits). Fetch with a real User-Agent and back off |
| RSSHub | Self-hosted only (`/api/radar/rules`, `/api/namespace`) | rsshub.app [verified] 403 behind a Cloudflare challenge | Code is MIT, Radar is AGPL-3.0. Point at the user's own instance |
| Feedspot | — | 403 Cloudflare | No API. SEO-driven "Top N" lists; ToS unclear. **Don't use** |
| Feedle | `https://feedle.world/search?q=` (HTML; each search is subscribable as RSS per the site) | site up; `/api` 404 | No documented API. Could be offered as a "search feed" channel only |
| Kill the Newsletter | `https://kill-the-newsletter.com/` | [verified] up | Open source; self-host or use the public instance |

---

## 4. Pitfalls

- **Privacy.** Never send the subscription list or OPML to a third party (Feedly related, Feedsearch, Podcast Index, etc.). Rules for the default setup:
  - Run all discovery locally: catalog, blogrolls, Hot Links, the user's own followed accounts.
  - Make every outbound lookup **opt-in per source**, send the *query only*, and show which service it goes to.
  - "Import my Mastodon/Bluesky follows" reads public data, but it should still be an explicit action.
- **Dead and stale feeds.** Curated lists rot fast. awesome-rss-feeds is from 2021, and many blogroll entries are dead. Re-verify catalog entries in CI (HTTP 200, parses, last post < 12 months) and show the last-post date in the preview. Kagi's list enforces "post within 12 months", which makes it a good freshness seed.
- **Spam and SEO directories.** Feedspot-style "Top 100" lists, AI-generated blogs, and affiliate sites. Prefer human-curated, licensed sources: Kagi (which bans LLM spam), ooh.directory, awesome-rss-feeds, blogrolls. Feedsearch-style crawlers return junk such as feeds of embedded widgets (the iNaturalist example), so rank feeds on the same domain first.
- **ToS and licensing.** Things to avoid or limit:
  - Feedly: non-compete and no mass export.
  - Reddit: Data API terms and aggressive rate limits.
  - Google and Bing News feeds: personal use only, so don't proxy them to other users or cache them publicly.
  - YouTube search: needs a key.
  - Feedspot.

  Directory data that is safe to bundle: CC0 (awesome-rss-feeds, Wikidata) and MIT (Kagi lists). Check the license of blogs.hn and similar lists before bundling, and attribute sources in the catalog JSON.
- **Rate limits.**
  - iTunes: about 20/min per IP.
  - arXiv API: 1 request per 3 s.
  - Wikidata: 60 s query limit, and a UA is required.
  - Mastodon: depends on the instance.
  - hnrss and community services: cache aggressively.
  - Debounce live search (≥300 ms) and cache results for 24 h.
- **Fragile scraping.** RSSHub-style rules and HTML feeds break whenever a site changes. Surface errors per channel, version the rules file, and let users edit rules rather than hiding failures.
- **Fediverse etiquette.** Honour `discoverable:false` and `indexable:false` on Mastodon accounts. Don't suggest following accounts that opted out of discovery.
- **Instance-specific behaviour.** Mastodon `/api/v1/accounts/search` needs auth while `/api/v2/search?type=accounts` worked keyless on mastodon.social. Code for both, and fall back to WebFinger (`/.well-known/webfinger?resource=acct:…` [verified]).
- **Podcasts.** iTunes `feedUrl` values are sometimes stale or private. Validate them with the preview fetch.
