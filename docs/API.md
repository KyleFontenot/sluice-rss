# Sluice APIs

Sluice serves three APIs over the same data. All need HTTPS in production;
examples use `https://sluice.kylefontenot.com`.

| API | Base | For | Auth |
|---|---|---|---|
| Native | `/api/v1` | Tailrace | `Authorization: Bearer <token>` |
| Miniflux-compatible | `/v1` | Miniflux clients | `X-Auth-Token: <token>` or HTTP Basic |
| Google Reader-compatible | `/accounts/ClientLogin`, `/reader/api/0` | Reeder, NetNewsWire, FeedMe and similar | `Authorization: GoogleLogin auth=<token>` |

Every token is a Sluice API token, so a token works with any of the three.
Failed logins are rate limited: 10 failures per 15 minutes per username and
per client address. Behind Cloudflare Tunnel set `SLUICE_TRUST_PROXY=true` so
the limit applies to the real client address.

## Private addresses are never fetched

Any account can make Sluice fetch an address (a feed, a website, a page to
watch, a price, a calendar, an icon, a podcast's chapters, an article's full
text), so Sluice refuses to fetch anything inside its own network: loopback
(`127.0.0.0/8`, `::1`, `localhost`), private ranges (`10/8`, `172.16/12`,
`192.168/16`), shared/CGNAT `100.64/10`, link-local (`169.254/16`, including
the `169.254.169.254` cloud metadata service, and `fe80::/10`), IPv6 unique
local `fc00::/7`, unspecified, multicast, broadcast and reserved addresses,
the documentation and benchmarking ranges, and IPv4-mapped, IPv4-compatible,
NAT64 (`64:ff9b::/96`) and 6to4 addresses that embed any of those.

The check is made when connecting, not just on the address as typed: a
host name is resolved and refused if it only resolves to such addresses (so
`localhost`, a name pointing at `10.0.0.5`, and DNS rebinding are all
refused), literal addresses are refused before anything is sent, every
redirect hop is checked, and only `http` and `https` are fetched. A refusal
reads `This address points inside the server's private network, which
Sluice doesn't fetch` (400 from lookups, previews and subscribe; a channel
that starts redirecting there gets it as `last_error`). It never names the
address or says whether anything answered there.

Guarded fetches ignore `HTTP_PROXY`, `HTTPS_PROXY` and `ALL_PROXY`: through
a proxy the guard could only see the proxy, not where it connects.

Server settings:

| Variable | Default | Effect |
|---|---|---|
| `SLUICE_FETCH_ALLOWLIST` | empty | Comma-separated exceptions: host names (`nas.lan`), whole domains (`*.lan` or `.lan`), addresses (`192.168.1.20`, `[fd00::5]`) and CIDR ranges (`10.0.0.0/24`). An allowed name may resolve anywhere; an allowed address or range may be reached by any name. Anyone with an account can then fetch it. |
| `SLUICE_ALLOW_PRIVATE_FETCH` | `false` | `true` turns the guard off. Only for a server whose every account is trusted. |

The AI endpoint is a different trust class: the server default
(`SLUICE_AI_BASE_URL`) and the endpoint an **admin** sets in their own AI
settings may be private (a local model at
`http://host.containers.internal:8012/v1`, say) without any allowlist. An
endpoint a regular user sets for themselves is guarded like any other
fetch. Inbound webhooks and newsletters are unaffected.

## Connecting existing apps

**Miniflux clients**: server URL `https://sluice.kylefontenot.com`, then either
your username and password, or an API key from
`sluice token create <username> "<app name>"` (or `POST /api/v1/tokens`).

**Google Reader clients** (in Reeder and NetNewsWire choose "FreshRSS" or
"Google Reader" as the account type): server URL
`https://sluice.kylefontenot.com`, your username and password. Some apps
want the API path as well; if so use the same URL; Sluice serves the API at
the root.

## Native API (`/api/v1`)

JSON in and out. Errors are `{"error": "message"}` with a matching status.
Times are RFC 3339 UTC.

### Channels and Feeds

Sluice has two kinds of objects where other readers have feeds and folders:

- A **channel** is one input stream: an RSS/Atom/JSON feed, a Lemmy
  community, a Hacker News list, a YouTube channel, a web page without a feed (see
  [Channel types](#channel-types)), plus the built-in pseudo-channels "Saved pages" (`kind: saved`) and the old
  "Digests" (`kind: digest`), and the AI channels Sluice writes (briefing, catch-up). Everything about fetching lives on the
  channel: its URL, title, full-text and scraper settings, AI triage
  default, icon, retention, errors. Entries belong to a channel.
- A **Feed** is a set of channels you put together and read as one, like a
  folder but not exclusive: a channel can be in any number of Feeds, or in
  none (it still fetches, and its entries are still in the reading list).
  Each membership has its own settings: `weight` (how much of the Feed the
  channel should make up, a number above 0, default 1), `ai_triage` (off,
  flag or hide in this Feed; `null` follows the channel) and `position`.
  The Feed itself has `use_proportions` (default true), `order`
  (`chronological`, `diverse` or `strictly_diverse`, default `diverse`) and
  `allow_quantity_overflow` (default true). `GET /feeds/{id}/stream`
  composes the Feed's timeline from these settings (see
  [Composed Feed stream](#composed-feed-stream)); `GET /entries?feed_id=`
  still lists the Feed's channels' entries in plain chronological order.

Every user always has at least one Feed: a new user starts with
"Uncategorized", and deleting the last Feed is refused with 409. Deleting a
Feed never deletes its channels.

Channel:

```json
{
  "id": 12, "title": "Keyboard Weekly", "url": "https://kb.example/feed.xml",
  "site_url": "https://kb.example/", "kind": "regular", "icon_id": 3,
  "full_text": false, "scraper_selector": null, "ai_triage": null,
  "disabled": false, "last_checked_at": "...", "next_check_at": "...",
  "last_error": null, "error_count": 0, "unread_count": 4,
  "created_at": "...", "feed_ids": [1, 5],
  "channel_type": "rss", "config": null,
  "brand": "rss", "is_social": false, "unsupported": null, "digest": null
}
```

`kind` is `regular`, `saved` (never fetched; a client may show it as part
of the reading list instead of as a channel) or `digest` (written by
Sluice, never fetched: the AI channels, `briefing` and `catchup`, and the
old "Digests" channel; see [AI channels](#ai-channels)). `digest` is the
channel's digest mode (see [Digests](#digests)), `null` when it never had
it. `feed_ids` lists
the Feeds the channel is in, in Feed order. `channel_type` is what the
channel is (`rss`, `website`, `lemmy`, `youtube`, `github`, `hackernews`,
`mastodon`, `bluesky`, `newsletter`, or `reddit` for channels added before
Reddit was set aside; the pseudo-channels are `rss`) and `config` its
type's settings (`null` for `rss`). For an `rss` channel `url` is the feed
document; for a `website` channel the watched page; for the other types it
is an address that identifies the channel (its site plus a fragment naming
the type and config, e.g.
`https://news.ycombinator.com/#hackernews:list=front&min_score=100`), which
Miniflux and Google Reader clients show as the feed address. Don't parse
it; use `channel_type` and `config`.

`brand` names the service the channel belongs to, for a brand mark next to
its name: `mastodon`, `bluesky`, `twitter` (a Nitter-style feed),
`lemmy`, `reddit`, `youtube`, `hackernews`, `github`, `substack`,
`lobsters` or `medium`; `rss` for any other feed and `web` for watched
pages and the pseudo-channels (show the channel's icon for those). It comes
from `channel_type`, else the feed's or site's host (`*.substack.com`,
`lobste.rs`, `medium.com`, `news.ycombinator.com`/`hnrss.org`,
`github.com`, `youtube.com`, `reddit.com`, `bsky.app`, well-known Mastodon
and Lemmy servers). `is_social` is true when the channel's posts are social
posts (see [Social posts](#social-posts)). `unsupported` is a sentence
saying why Sluice no longer checks the channel, for a type it has set aside
(Reddit: see [Reddit](#reddit)), else `null`; show it with a way to
unsubscribe.

Feed:

```json
{
  "id": 5, "title": "Morning", "position": 1, "use_proportions": true,
  "order": "diverse", "allow_quantity_overflow": true,
  "channel_count": 7, "unread_count": 120
}
```

Membership: `{"feed_id": 5, "channel_id": 12, "weight": 2.0, "ai_triage": null, "position": 0}`.

### Routes

| Method and path | Body / query | Result |
|---|---|---|
| `POST /auth/login` | `{username, password, device_name?}` | 201 `{token, user}` |
| `POST /auth/logout` | | 204, revokes the token used |
| `GET /me` | | user |
| `POST /me/password` | `{current_password, new_password}` (8 to 1024 characters) | `{signed_out_devices}`: every other device is signed out; 403 if the current password is wrong |
| `GET /tokens` / `POST /tokens` / `DELETE /tokens/{id}` | `{name}` to create | list (`current` marks yours) / 201 `{id, token}` / 204 |
| `GET /channels`, `GET /channels/{id}` | | `{channels: [channel]}` / channel |
| `POST /channels/lookup` | `{input}` | `{candidates, results, notice}`: what the input could be, without fetching anything (see [Adding channels](#adding-channels)) |
| `POST /channels/preview` | `{spec}` or `{input}` | what subscribing would bring, fetched now and not stored (see [Adding channels](#adding-channels)) |
| `POST /channels` | exactly one of `{url}`, `{spec}`, `{input}`; plus `feed_ids?`, `weight?`, `title?` | 201 channel, added to the given Feeds (none by default; 404 if one isn't yours) with `weight` (default 1) in each. `url` may be a web page; Sluice finds its feed. 409 if you already have it. See [Adding channels](#adding-channels) |
| `PATCH /channels/{id}` | `{title?, url?, site_url?, disabled?, full_text?, scraper_selector?, ai_triage?, feed_ids?, config?, digest?}` | channel. `feed_ids` sets the whole list: the channel joins the missing Feeds (default settings) and leaves the others. `config` changes a typed channel's settings (see [Channel types](#channel-types)) |
| `DELETE /channels/{id}` | | 204; its entries go too |
| `POST /channels/{id}/refresh` | | checks now: `{result: updated|not_modified|failed, ...}`; a channel without an icon also gets another look for one |
| `POST /channels/refresh` | | 202, queues every channel |
| `GET /feeds`, `GET /feeds/{id}` | | `{feeds: [Feed]}` in `position` order / Feed |
| `POST /feeds` | `{title, position?, use_proportions?, order?, allow_quantity_overflow?}` | 201 Feed, last unless `position` is given. 409 if the title is taken (ignoring case) |
| `PATCH /feeds/{id}` | any Feed settings, `title` included | Feed |
| `DELETE /feeds/{id}` | | 204; its channels stay. 409 for your last Feed |
| `GET /feeds/{id}/channels` | | `{channels: [membership + {channel}]}`: the Feed's memberships in order, each with its channel object |
| `PUT /feeds/{id}/channels/{channel_id}` | `{weight?, ai_triage?, position?}` (body optional) | adds the channel to the Feed (201) or changes its settings there (200); membership. 400 for a weight ≤ 0 or an unknown mode |
| `DELETE /feeds/{id}/channels/{channel_id}` | | 204; the channel stays. 404 if it isn't in the Feed |
| `GET /feeds/{id}/stream` | `cursor?`, `limit?` (1–200, default 50) | `{entries, skipped, cursor, done}`: the Feed's composed timeline, one page (see [Composed Feed stream](#composed-feed-stream)) |
| `POST /feeds/{id}/preview` | `{use_proportions?, order?, allow_quantity_overflow?, weights?}` | the last 7 days composed with these hypothetical settings (see [Feed preview](#feed-preview)) |
| `GET /integrations` / `PUT /integrations` | `{reddit_client_id?, nasa_api_key?}` (string, or `null` to remove) to set | `{reddit_client_id_set, nasa_api_key_set}`; the values are never sent back. Reddit's is dormant while Reddit is set aside (see [Reddit](#reddit)); NASA's is used by `apod` channels (see [Content channels](#content-channels)) |
| `GET /newsletters`, `POST /newsletters/secret`, `GET`/`DELETE /newsletters/notices/{id}` | | newsletters received by email (see [Newsletters by email](#newsletters-by-email)) |
| `POST /cards`, `/cards/...` | | dashboard card channels: weather, markets, sky, calendar, scores (see [Dashboard cards](#dashboard-cards)) |
| `POST /events`, `/events/...`, `/hooks/...` | | event channels: page watcher, price tracker, webhook, releases, earthquakes (see [Event channels](#event-channels)) |
| `POST /inbound/email` | raw message, `Authorization: Bearer <inbound secret>` | 201/200 `{status, ...}` (see [Newsletters by email](#newsletters-by-email)) |
| `GET /worldnews/outlets` | | `{outlets, regions, defaults}`: the outlets a World News channel can read (see [World News](#world-news)) |
| `POST /discover` | `{url}` | `{feeds: [{url, title, type}]}` (feed documents found at the address) |
| `GET /entries` | `status` (comma list of unread, read, removed), `starred`, `saved`, `channel_id`, `feed_id` (the Feed's channels), `q` (full-text), `before_id`, `after_id`, `order` (published, created, changed, id, saved), `direction` (desc, asc), `limit` (≤1000), `offset` | `{total, entries}`, newest first by default |
| `GET /entries/{id}` | | entry |
| `PUT /entries/{id}/playback` | `{position, duration?, finished?}` (seconds) | where you are in the entry's audio or video: `{entry_id, position, duration, finished, updated_at}`; `finished` defaults to true within 5 s of `duration`. 404 if the entry isn't yours |
| `DELETE /entries/{id}/playback` | | 204; forgets the place |
| `GET /playback` | `limit?` (default 20, ≤200), `include_finished?` | `{playback: [...]}`, most recently played first: "continue listening" |
| `GET /entries/{id}/chapters` | | `{chapters: [{start, title, url?, image?}], source}` for a podcast episode with Podcasting 2.0 chapters (`extra.chapters_url`), fetched by the server and cached an hour; `{chapters: []}` otherwise. 502/504 when the chapters file can't be had |
| `POST /entries/state` | `{ids, status?, starred?, saved?}` | `{changed}`; for replaying offline changes, ≤5000 ids |
| `POST /saved` | `{url}` | 201 entry: saves any web page for later (see below) |
| `POST /entries/mark-read` | `{channel_id? or feed_id?, before?}` | `{changed}`; `feed_id` covers the Feed's channels; `before` limits to entries first seen by then |
| `GET /sync` | `since` (cursor, 0 at first), `limit` (≤5000) | see below |
| `GET /opml` / `POST /opml` | OPML body to import | OPML / `{created, already_subscribed, invalid}` (see [OPML](#opml)) |
| `GET /discover/edition`, `/discover/...` | | Discover: a daily edition of posts from sources you don't follow, reactions, interests, suggested channels (see [Discover](#discover)) |
| `GET`/`PUT /feeds/{id}/adaptive` | `{enabled}` | adaptive proportions for a Feed (see [Discover](#discover)) |
| `GET /icons/{id}` | | the icon's bytes with its `Content-Type`; **no auth needed** (see below) |

Entries carry `channel_id`, `filtered_reason` (why it's in the Filtered
bin), `score` (raised by boost rules, lowered by demote rules), `full_text`
(whether `content` is the extracted article), `also_in` (other channels
that carried the same story), `saved_at` and `engagement` (the source's raw
number: Lemmy and Reddit score, HN points, Mastodon favourites + 2 × boosts, Bluesky
likes + 2 × (reposts + quotes), YouTube likes; `null` for feeds and
websites), and `comment_count` (comments at the source: Lemmy, Hacker
News; `null` when the source doesn't say). Engagement and comment counts are
refreshed on every poll that still returns the post, without a sync change
(they would change on every poll); a client sees the new values next time it
loads the entry.

`digest` is set on entries Sluice writes (channel digests, briefings,
catch-ups) and `in_digest` on posts a channel digest covers (see
[Digests](#digests)); both `null` otherwise.

`thin` is true when the feed's text is next to nothing and no article has
been extracted yet: a link aggregator's item (Lobsters, Hacker News,
Lemmy and Reddit link posts) whose description is only a "Comments" link or
a score line, or a teaser under
about 280 characters with no real media. Social posts (Mastodon, Bluesky,
Reddit self posts) are their own content: only one that is essentially a
link (under about 40 characters of its own text) is thin. YouTube and
GitHub channels never are. The server fetches the article of thin entries
by itself, whatever the channel's `full_text` setting (a few at once after
each refresh, and up to 50 a pass, every 15 minutes, for unread or saved
entries of the last 14 days; at most 3 tries an entry; links to videos,
images and PDFs aren't tried). For a social post the article goes below the
post's own text. A client showing a `thin` entry can call
`POST /entries/{id}/fetch-content` itself, and show a link to the article
(and `comments_url`) when that fails. When the content's only discussion
link is a Lobsters, Hacker News or Reddit comments page, it becomes the
entry's `comments_url` if it had none, and the native API leaves that
boilerplate (a lone "Comments" link, hnrss's "Article URL / Comments URL /
Points" lines) out of `content` until the article replaces it. The Miniflux
and Google Reader APIs send the content as stored.

#### Social posts

Mastodon statuses, Bluesky posts and tweets have no title, so Sluice
doesn't make one up: their entries have `"title": ""` and
`"is_social": true`, and carry who wrote them:

```json
{
  "title": "", "is_social": true, "author": "Eugen Rochko",
  "author_handle": "@Gargron@mastodon.social",
  "author_avatar": "https://files.mastodon.social/accounts/avatars/.../original/x.png",
  "content": "<p>Somehow it's been a year since I stepped down...</p>"
}
```

Show the author (avatar, name, handle) and the text instead of a title.
Entries are social posts when their channel is a `mastodon` or `bluesky`
channel, or a plain feed recognised as one account's posts: a Mastodon
account's `https://instance/@user.rss` (also GoToSocial's
`/@user/feed.rss` and `/users/user.rss`, and `/tags/tag.rss` on well-known
servers), a Bluesky profile's `https://bsky.app/profile/{handle}/rss`, or
a Nitter-style `https://nitter.../{user}/rss`. For those feeds the handle
comes from the address, the avatar from the feed's image (Mastodon's; a
Bluesky profile feed has none, so show the channel icon) and the name from
the feed's title when items don't name an author.

- `author_handle`: `@user@instance` (Mastodon, remote accounts keep their
  own instance), `@handle.bsky.social` / `@example.com` (Bluesky),
  `@user` (Nitter); `null` for hashtag feeds and Bluesky feeds addressed
  by DID.
- `author_avatar`: an absolute `https` URL on the service's own media
  server (Sluice doesn't proxy images); load it with
  `referrerpolicy="no-referrer"`. Boosts and reposts aren't stored (API
  channels skip them), so the author is always the post's own. Avatars of
  posts already stored are refreshed when a poll returns the post again.
- A Mastodon content warning, which used to be the title, is the first
  line of `content` (`<p><strong>CW: ...</strong></p>`).
- Miniflux and Google Reader clients, AI prompts and digests, the Feed
  preview's and `POST /rules/test`'s `entries` need a title: they get the start of the post's text instead (about 80
  characters, cut on a word, ending in `…`), or the post's address when it
  has no text. The same goes for any other entry without a title.

Entries stored before Sluice kept authors (migration 0012) get
`is_social` and an empty title from their channel; their avatar and handle
fill in on the channel's next poll that returns them. The upgrade sends
every channel (for `brand` and `is_social`) and every social post to sync
clients again, and later avatar or handle changes are sync changes too.

#### YouTube videos

Entries that are YouTube videos (from a `youtube` channel, or any entry
whose `url` is a `youtube.com/watch?v=`, `youtu.be/`, `/shorts/` or
`/live/` link, as Lobsters, Hacker News or Lemmy items often are) carry:

```json
{"video_id": "hUYP14z7zOQ", "video_kind": "video", "duration_seconds": 1386}
```

- `video_id`: the video's id, from the address; `null` for anything else.
  Embed it with `https://www.youtube-nocookie.com/embed/{video_id}`.
- `video_kind`: `video`, `short`, `live` (streaming now) or `upcoming` (a
  scheduled stream or premiere); `null` until looked up. A `/shorts/` link
  (YouTube's feeds link Shorts that way) is `short` straight away.
- `duration_seconds`: the length; `null` for streams and premieres, and
  until looked up.

The server looks each new video up once, without an API key: its watch
page gives the length (`<meta itemprop="duration">`, else
`lengthSeconds`), whether it is a Short (`isShortsEligible`, the feed's
`/shorts/` link, or for videos of three minutes or less whether
`HEAD /shorts/{id}` answers 200 rather than redirecting to `/watch`) and
whether it is live or upcoming. Lookups run in the background right after a
refresh that stored new entries and every 15 minutes (up to 60 entries a
pass, 4 pages at once, entries of the last 30 days, at most 3 tries each;
the same video in several entries is fetched once). Streams and premieres
are looked at again every 20 minutes until they are plain videos (a stream
that ended has a length). The results are sync changes. Entries stored
before migration 0015 are looked up too when they are under 30 days old.

A `youtube` channel with `"include_shorts": false` keeps its Shorts out of
the lists: they are stored with `status: "removed"` and
`filtered_reason: "short"` (in the Filtered bin), as they arrive or once
the lookup finds them. Turning it off moves the Shorts the channel already
has there; turning it back on (`PATCH /channels/{id}` with
`{"config": {"include_shorts": true}}`, or `null`) brings them all back
as unread. A Short rescued by hand stays rescued.
#### Structured extras (`extra`) and playback

Entries of the content channel types carry `extra`, a JSON object whose
`type` says what it holds (absent on other entries):

| `extra.type` | From | Fields |
|---|---|---|
| `keyword` | `keyword` | `query`, `sources` (which searches found it: `news`, `bing`, `hackernews`, `arxiv`, `stackexchange`, `lemmy`, `mastodon`, `bluesky`; several when they agree) |
| `wikipedia_onthisday` | `wikipedia` daily | `date`, `lang`, `events: [{year, text, pages: [{title, url, thumbnail?, description?}]}]` (newest year first) |
| `wikipedia_featured` | `wikipedia` daily | `date`, `lang`, `title`, `description`, `extract`, `image?` |
| `wikipedia_picture` | `wikipedia` daily | `date`, `title`, `image` (a thumbnail for display), `full`, `width`, `height`, `caption`, `artist`, `credit`, `license`, `license_url` |
| `wikipedia_news` | `wikipedia` daily | `date`, `lang`, `stories: [{html, text, links: [{title, url, description?, thumbnail?}]}]` |
| `wikipedia_dyk` | `wikipedia` daily | `date`, `lang`, `facts: [{html, text}]` |
| `wikipedia_revision` | `wikipedia` article | `article`, `article_url`, `lang`, `revid`, `parentid`, `user`, `delta` (bytes), `comment`, `section`, `diff_url`, `added: [text]`, `removed: [text]` (a few changed passages, as plain text) |
| `apod` | `apod` | `date`, `media_type` (`image`, `video`, `other`), `image` (for display), `hd_image`, `video_url`, `video_id` (YouTube: play it like a [YouTube video](#youtube-videos)), `credit`, `alt`, `source` (`api` or `feed`) |
| `podcast` | `podcast` | `duration` (s), `episode`, `season`, `image`, `audio_url`, `audio_type`, `audio_size`, `chapters_url`, `transcript_url` |
| `review` | `letterboxd` | `service`, `work`, `year`, `rating` (0.5–5, `null` when unrated), `liked`, `rewatch`, `watched` (date), `poster`, `has_review`, `tmdb_id`; `list: true` for a list rather than a film |

`extra` changes (a keyword post found by one more source, a newer diff
summary) are sync changes. Podcast episodes also fill `duration_seconds`.

Entries the user has started playing carry `playback`
(`{position, duration, finished, updated_at}`), as `PUT
/entries/{id}/playback` set it. Playback positions are per user and are
not sync changes (they change every few seconds): read them with the entry
or from `GET /playback`.

`prominence` (0 to 3) says how prominently to show an entry: 0 normal, 1
notable, 2 top story (fading), 3 top story. Only World News sets it today
(see [World News](#world-news)); clients should lead with entries of
prominence 2 or more, and the [composed stream](#composed-feed-stream) puts
them at the top of the page they appear in. World News entries also carry a
`story` object (absent on other entries).

### Channel types

`channel_type` and `config` per type. A `spec`, as `/channels/lookup` and
`/channels/preview` return it and `POST /channels` takes it back, is

```json
{"config": {"kind": "lemmy", "config": {"instance": "lemmy.ca", "target": {"type": "community", "name": "woodworking"}, "min_score": 50}},
 "fetch_url": "...", "title": "Woodworking on lemmy.ca (50+ points)", "site_url": "https://lemmy.ca/c/woodworking", "icon_url": "..."}
```

where `config.kind` is the type and `config.config` the type's settings
(the channel's `config` once subscribed). Everything but `config` is
optional. A client may change `config` (e.g. a threshold slider) and send
the spec back with the other fields as they were: the server derives
`fetch_url` from `config` for every type (for `rss` and `website` it is
`config.url`; a `fetch_url` sent by the client is never fetched), and the
title too where it follows from the config (Hacker News, Lemmy
communities, GitHub, hashtags), so `POST /channels {spec}` and `POST /channels/preview {spec}`
always act on the config.

| Type | `config` | Notes |
|---|---|---|
| `rss` | (null) | a feed document; fetched with conditional GET as always |
| `website` | `{url}` | a page without a feed: each poll looks for new article links on it; every new entry gets its article fetched (full text) |
| `lemmy` | `{instance, target: {type: "community", name} or {type: "user", name}, sort?: "hot"/"active"/"new"/"top_day"/"top_week"/"top_month", min_score?, include_nsfw?}` | see [Lemmy](#lemmy) |
| `reddit` | `{target: {type: "subreddit" or "user", name}, sort: "hot"/"new"/"rising"/"top", min_score?, broker?, timeframe?: "hour"/"day"/"week"/"month"/"year"/"all", limit?, interval_hours?}` | read through a [data provider](#data-providers) (`broker` set; subreddits only); without one, set aside: can't be added, existing channels aren't polled; see [Reddit](#reddit) |
| `instagram` | `{handle, broker?, interval_hours?}` | a public account's posts and reels, read through a [data provider](#data-providers) |
| `tiktok` | `{handle, broker?, interval_hours?}` | a public account's videos, read through a [data provider](#data-providers) |
| `youtube` | `{target: {type: "channel", id} or {type: "playlist", id}, include_shorts?}` (handles are resolved to a channel id) | only the last 15 videos are available. `include_shorts: false` keeps Shorts in the Filtered bin (see [YouTube videos](#youtube-videos)); absent means true |
| `github` | `{owner, repo, track: {type: "releases"} or {type: "tags"} or {type: "commits", branch?}}` | |
| `hackernews` | `{list: "front"/"newest"/"best"/"show"/"ask", min_score?}` | `min_score`: stories that reached that many points (front: within 48 h) |
| `mastodon` | `{instance, target: {type: "account", username, id?} or {type: "hashtag", tag}, min_score?}` | engagement is favourites + 2 × boosts |
| `bluesky` | `{target: {type: "account", actor, handle?} or {type: "hashtag", tag} or {type: "feed", uri, name?} or {type: "list", uri, name?}, min_score?}` | engagement is likes + 2 × (reposts + quotes). `feed` is a custom feed (`at://…/app.bsky.feed.generator/…`) and `list` a list's posts (`at://…/app.bsky.graph.list/…`), read through the public AppView without an account; `bsky.app/profile/{who}/feed/{rkey}` and `/lists/{rkey}` links are recognised |
| `worldnews` | `{regions, sources?, custom_sources?, min_outlets_for_top, min_outlets, summarize, home_region}` | many outlets' feeds grouped into stories, one entry per story (see [World News](#world-news)) |
| `keyword` | `{query, sources?, exclude?, hn_min_points?, arxiv_categories?, stackexchange_site?, stackexchange_tags?, lemmy_instance?, mastodon_instance?, news_locale?}` | one search watched across several sources, merged (see [Content channels](#content-channels)) |
| `wikipedia` | `{lang, target: {type: "daily", sections} or {type: "article", title, min_bytes?}}` | Wikipedia's front page of the day, or an article's substantive edits |
| `apod` | `{}` | NASA's Astronomy Picture of the Day |
| `podcast` | `{url, apple_id?, spotify_id?}` | a podcast's RSS feed with episode durations, chapters and playback |
| `letterboxd` | `{username}` | a Letterboxd member's diary and reviews |
| `goodreads` | `{user_id, shelf?}` | recognised only: Goodreads has no feeds any more, so it can't be added (see [Content channels](#content-channels)) |
| `newsletter` | `{sender, list_id, from}` | received by email, never fetched; created by the first email from a sender (see [Newsletters by email](#newsletters-by-email)); `url` and `config` can't be changed |

Posts of every type go through the same pipeline as feed entries: their
HTML is sanitised, then dedup, rules, full text, AI triage. Lemmy, Hacker
News, Mastodon and Bluesky return every qualifying post of their window on
each poll: a post Sluice already has only gets its `engagement` refreshed
(read state, stars, rule effects and AI verdicts stay); a post that crosses
`min_score` later arrives as a new entry then.

`PATCH /channels/{id} {config}` merges the given keys into the channel's
config (`null` removes a key, e.g. `{"config": {"min_score": null}}`),
validates the result against the type (400 if invalid, or for an `rss`
channel), changes `url` to match, forgets what the fetcher remembered and
checks the channel again within a minute. Entries already stored stay. A
title Sluice made from the config (e.g. "Hacker News front page (100+
points)") follows the new config; a title you set yourself stays. (Sluice
tells them apart by comparing the current title with the one the old
config would get, with any threshold.)

A failed check sets `last_error` and `error_count` as for feeds; a
failure of Sluice's own database during a check (e.g. busy) is not the
channel's error: it isn't recorded and the check is retried within a few
minutes. When a service refuses Sluice (a network block, rate limits) the error says
so in words a person can act on, and the next try waits at least 6 hours.

#### Lemmy

A Lemmy community or user, read through Lemmy's public HTTP API v3 (no
account). `instance` is the server it is read from; `name` is the
community's or user's name there, or `name@home` for one of another server
read through `instance`. Resolving moves a community to its home instance
when that server answers (`!woodworking@lemmy.ca` found on lemmy.world is
read from lemmy.ca, which has every post and the real counts).

- `sort` (default: `hot` for a community, `top_day` with a `min_score`,
  `new` for a user) is the listing polled, 50 posts at a time.
- `min_score`: only posts with at least that score (upvotes − downvotes).
  Each poll also re-checks the newest 50 posts (those of the last 7 days),
  so a post arrives once it crosses the threshold and its `engagement` is
  refreshed after that.
- `include_nsfw` (default false): posts marked NSFW, and every post of an
  NSFW community, are left out unless set. Pinned posts are skipped.
- Entries keep the post's title (not social posts) plus `author` (display
  name), `author_handle` (`@user@home-instance`) and `author_avatar`.
  `comments_url` is the post on `instance`; a link post's `url` is the
  linked article, an image or text post's `url` is the Lemmy post. The body
  (markdown) becomes HTML, followed by a "N points, N comments" line (left
  out of native API `content` as boilerplate). A link post with little text
  is `thin`, so the article is fetched as for Hacker News.
- The title Sluice gives a community follows the config ("Woodworking on
  lemmy.ca (50+ points)"); a user is titled from their profile.

Why v3: every major instance (lemmy.world, lemmy.ml, sh.itjust.works,
programming.dev, lemmy.zip, lemmy.ca, feddit.org...) runs Lemmy 0.19,
which only has `/api/v3` (`/api/v4` answers 404 there as of December
2026); Lemmy 1.0 adds `/api/v4` and keeps v3 for existing clients.

### Content channels

Channel types that bring a kind of content rather than one site's feed.
Each is recognised by the Add box (`/channels/lookup`), previews like any
other, and its entries carry structured `extra` data (see
[Structured extras](#structured-extras-extra-and-playback)).

**Keyword watches (`keyword`).** One query watched across the sources you
pick (default: Google News and Hacker News):

| Source | Read from | Notes |
|---|---|---|
| `news` | Google News search RSS (`news.google.com/rss/search?q=…+when:7d`) | for personal, non-commercial use under Google's terms; `news_locale` (e.g. `en-GB`) picks the edition |
| `bing` | Bing News RSS (`bing.com/news/search?format=rss`) | links go to the article, not Bing's redirect |
| `hackernews` | HN Algolia, stories of the last 7 days | `hn_min_points` |
| `arxiv` | arXiv API, newest first | `arxiv_categories` (e.g. `cs.DB`); arXiv rate-limits, so a busy moment skips it |
| `stackexchange` | Stack Exchange API | `stackexchange_site` (default `stackoverflow`), `stackexchange_tags` |
| `lemmy` | Lemmy search (`lemmy_instance`, default lemmy.world) | |
| `mastodon` | the hashtag timeline of the query (`mastodon_instance`, default mastodon.social) | Mastodon only searches post text for signed-in users |
| `bluesky` | Bluesky post search (`api.bsky.app`) | social posts get the start of their text as a title |

Results are merged: the same story (same address, ignoring `www`,
tracking parameters and fragments, or the same headline) is one entry with
every source that found it in `extra.sources`. Posts whose title or text
contain an `exclude` word (whole words, case-insensitive) are left out.
Each poll keeps the newest 60, with every source getting a fair share. A
source that fails is skipped for that poll (the channel errs only if
every source fails). Inputs: `watch: solar power`, `keyword: "rust lang"`.

**Wikipedia (`wikipedia`).** With `{type: "daily", sections}` (any of
`onthisday`, `featured`, `picture`, `news`, `dyk`; default the first
four) one entry per section per day from Wikipedia's featured-content feed
in `lang` (`en`, `de`, `fr`, …; not every language has every section).
With `{type: "article", title, min_bytes?}` one entry per substantive edit
of the article: minor edits, edits by bots (`bot` group) and reverts
(`mw-reverted`, `mw-undo`, `mw-rollback`, `mw-manual-revert` tags) are
skipped, as are edits changing fewer than `min_bytes` (default 200) bytes;
each entry summarises the diff (`extra.added` / `extra.removed`). Inputs:
`wikipedia`, `on this day`, `wikipedia:de`, a `…wikipedia.org/wiki/Title`
link (an article) or the Main Page (daily).

**NASA APOD (`apod`).** The last week of Astronomy Pictures of the Day
from `api.nasa.gov/planetary/apod`, with the user's key (`PUT
/integrations {nasa_api_key}`) or NASA's shared `DEMO_KEY` (30 requests an
hour per address). When the API doesn't answer within 12 s, Sluice reads
NASA's keyless APOD RSS feed (`science.nasa.gov/feed/apod-basic/`) instead,
which has the same pictures, credits and explanations. Videos on YouTube
carry `extra.video_id` and `extra.video_url` (the entry's own `url` is
NASA's page). Inputs: `apod`,
`apod.nasa.gov` or `science.nasa.gov/apod` links.

**Podcasts (`podcast`).** A podcast's RSS feed. `POST /channels/lookup`
recognises Apple Podcasts links (`podcasts.apple.com/…/id123`, resolved
through the iTunes lookup API), Spotify show links
(`open.spotify.com/show/…`: Spotify has no feeds, so Sluice finds the show
of the same name in Apple's directory; when there is none the lookup says
so) and a search for a show's name lists podcasts from the iTunes search
API. Entries keep their audio enclosure, `duration_seconds`, artwork,
`episode`/`season`, and `chapters_url` for `GET /entries/{id}/chapters`.
A plain feed address (typed, or found on a site's page) resolves to
`podcast` when the feed is a podcast: Apple's `itunes` namespace and an
audio episode, or audio enclosures on most items (video feeds stay `rss`).
A feed can still be added as `rss` by sending that config; the player works
for any entry with an audio enclosure.

**Letterboxd (`letterboxd`).** `letterboxd.com/{username}/rss/`: diary
entries and reviews (title "Film (Year)", the poster as the image, stars
and ♥ at the top of the text) and lists. Inputs: any
`letterboxd.com/{username}/…` page, or `letterboxd:username`.

**Goodreads.** Goodreads removed its RSS feeds: `review/list_rss/{id}`
and `user/updates_rss/{id}` answer 404 for every account (checked
December 2026), and its API closed in 2020. Goodreads links are recognised
so the Add box can say so (`notice`), but no channel is offered.

### Adding channels

The add-a-channel flow is lookup (as the user types), preview (when they
pick something), subscribe.

**`POST /channels/lookup {input}`** answers right away: `input` is read
locally (an address, `!woodworking@lemmy.ca 50`, `hn 100`,
`@user@mastodon.social`, a YouTube `@handle`, a bare name...). Lemmy
input: `!community@instance`, `https://instance/c/community`,
`https://instance/c/community@other`, `https://instance/u/user`,
`https://instance/feeds/c/community.xml` (a Lemmy RSS feed becomes a
`lemmy` channel, with scores), `@user@instance` on a well-known Lemmy server
(on other servers `@user@host` reads as Mastodon, and subscribing falls back
to the Lemmy user when the server turns out to be Lemmy), a bare
`!community` (guesses on lemmy.world, lemmy.ml and sh.itjust.works, plus a
search), and a trailing threshold or sort (`50`, `top`, `top day`, `new`,
`active`). Only for a bare name (when every reading is a guess) are public
directories searched as well (Bluesky, mastodon.social, Lemmy communities
on lemmy.world and lemmy.ml, and iTunes podcasts; only the query is sent,
with an 8 s limit). `results` lists what they found, best first, followed
by the offline guesses (`source: "guess"`, e.g. `!<name>@lemmy.world`); a
directory that fails is simply left out.

Reddit input (`r/name`, `u/name`, reddit.com addresses) is recognised but
left out of `candidates`; `notice` says why instead, and for a subreddit
suggests the biggest Lemmy community of the same name, which (with the
others found) is in `results`: `"notice": "Reddit closed its feeds and
public API in late 2026, so Sluice can't follow subreddits. Try Lemmy:
!woodworking@lemmy.ca"`. `notice` is `null` otherwise.

```json
{
  "candidates": [
    {"label": "Lemmy community !woodworking@lemmy.world", "kind": "lemmy", "confidence": "guess",
     "spec": {...}, "subscribed_channel_id": null}
  ],
  "results": [
    {"title": "Woodworking (!woodworking@lemmy.ca)", "description": "...", "site_url": "...", "icon_url": "...",
     "followers": 9522, "source": "lemmy", "kind": "lemmy", "label": "...",
     "spec": {...}, "subscribed_channel_id": 12}
  ],
  "notice": null
}
```

Candidates are best first; `confidence` is `high`, `medium`, `low` or
`guess`. `source` is `bluesky`, `mastodon`, `lemmy`, `itunes` or `guess`;
`followers` is what the directory reports, when it does.
`subscribed_channel_id` is set when you already have that channel: same
type and config, ignoring case where the service does (subreddit,
account, repository names) and what resolution fills in (a Mastodon
account id, a Bluesky DID for its handle); for feeds and pages, the same
address. A channel also matches what it was added as when that resolved
to something else: a YouTube `@handle` or custom URL matches the channel
id it resolved to, a GitHub repository its releases even when it fell back
to tags, a site address the feed it led to. (Channels added before Sluice
kept these keys only match by their resolved form.) Nothing is fetched,
so a candidate may still fail to resolve. 400 for an empty input.

**`POST /channels/preview {spec}` or `{input}`** resolves the channel (a
YouTube handle to its channel id, a page to the feed it advertises, ...)
and fetches it, storing nothing. With `input`, its readings are tried best
first. At most 20 s (504 after that). Previews are kept for 5 minutes, so
subscribing to the returned `spec` right after doesn't fetch again.

```json
{
  "spec": {...}, "kind": "hackernews", "title": "Hacker News front page (100+ points)",
  "site_url": "https://news.ycombinator.com/", "icon_url": "...",
  "posts": [{"title": "...", "url": "...", "published": "...", "image": null, "engagement": 312,
             "comments": 85, "author": "pg", "author_avatar": null, "author_handle": null}],
  "posts_per_week": 140.5, "last_post_at": "...",
  "warnings": ["Only the last 15 videos are available"],
  "subscribed_channel_id": null
}
```

`posts` are the first 5 the channel returns; a social post's `title` is the
start of its text, and its author's avatar and handle are given. `posts_per_week` comes from
the dates of the posts returned (`null` with fewer than two dated posts).
`warnings` are sentences to show as they are, e.g. "No posts in 6 months",
"No posts right now", the YouTube limit, that a page without a feed will
be watched, or that a service is refusing this server (then `posts` is
empty and subscribing still works: the channel is created with the error
and retried later). Errors: 400 when the input can't be read as a channel or
the config is invalid, 404 when the community, account or page doesn't
exist, 422 for Reddit (a spec, or input whose best reading is Reddit; the
error is the same sentence as the lookup's `notice`), 502 when the site
fails or answers with something unusable.

**`POST /channels`** with `{spec}` subscribes to a spec from either answer;
with `{input}` to the best reading of the text (an address goes through
feed discovery as with `{url}`, and becomes a `website` channel when the
page has no feed). An `rss` spec uses the same path as `{url}`. `weight`
(a number above 0) applies to every Feed in `feed_ids`. Errors: 400 for
none or several of `url`/`spec`/`input`, an invalid weight or an
unreadable input; 404 / 422 / 502 as for preview; 409 if you already have
the channel.

### Reddit

Reddit closed its RSS feeds (November 13, 2026) and its public API to
unregistered apps. Subreddits can be read again through a
[data provider](#data-providers) with your own key; without one, Reddit
stays set aside as follows:

- `POST /channels/lookup` still recognises Reddit input but leaves it out of
  `candidates` and explains it in `notice`, with Lemmy communities of the
  same name in `results` (see [Adding channels](#adding-channels)).
- `POST /channels/preview` and `POST /channels` with a Reddit spec, or
  input whose best reading is Reddit, answer 422 with that sentence.
- Existing Reddit channels are kept with their entries, read state, stars
  and saved pages, but never polled (the scheduler skips them; a manual
  refresh answers `failed`). Their `unsupported` and `last_error` say
  "Reddit closed its feeds in November 2026, so Sluice no longer checks
  this channel. Its posts stay until you unsubscribe" (migration 0014 set
  `last_error` and sent the channels to sync clients again). Their config
  can't be changed (422); deleting them works as for any channel.
- `GET`/`PUT /integrations` (`reddit_client_id`) still store an "installed
  app" client id, and the server keeps its Reddit fetcher (JSON, RSS and
  app-only OAuth) compiled and tested, but nothing uses them while Reddit is
  set aside.

With a data provider for Reddit (Bright Data's free tier, or AnyAPI):

- `/channels/lookup` returns subreddit candidates with `broker: "auto"` in
  their config and a `provider` object, and `notice` is null; a set-aside
  channel of the same subreddit comes back as `subscribed_channel_id`.
- `POST /channels/{id}/reactivate` turns a set-aside channel back on (its
  config gets `broker: "auto"`, its entries stay, it's checked within a
  minute): `ChannelJson` back, 422 without a provider or for a user (`u/`)
  channel, which providers don't offer.
- Polling follows the [budget plan](#the-reddit-budget-plan).

### Data providers

Instagram, TikTok and Reddit have no feeds or open APIs, so Sluice reads
them through a **data provider** ("broker"): a paid or free-tier service
that fetches public posts and returns them as JSON. **Each user supplies
their own key and pays the provider directly** (no key ships with Sluice).
Sluice calls a provider only for channels the user added, a preview they
asked for, or the Test key button, always within the caps below. The user
is responsible for complying with the terms of the provider and of the
source platforms; `GET /brokers` returns that notice as `notice`.

| Provider | id | Offers | Billing |
|---|---|---|---|
| [AnyAPI](https://getanyapi.com) | `anyapi` | Instagram posts and reels, TikTok videos, subreddit posts | prepaid wallet; each call returns its `costUsd`; new accounts get $0.10 once |
| [Bright Data](https://brightdata.com) (Reddit posts scraper) | `brightdata` | subreddit posts | **free tier**: 5,000 records a month (one record = one post), renewed on the 1st, no card; past it $1.50 per 1,000, which Sluice never uses |

Which provider reads a channel is its config's `broker`: an id, or `auto`
(the user's choice for that platform, else a free-tier provider, else the
first with a key). Calls to AnyAPI always carry `max_cost_usd`, the
smaller of the call's estimate and what is left under the spend cap.

#### Caps

- **Spend cap** (paid providers): `spend_cap_usd`, default **$2** a month
  for all paid providers together, counted from what the providers report
  (`costUsd`; the estimate when a call reports nothing). A call whose
  estimate would pass the cap isn't made.
- **Record cap** (free tiers): per provider, default 90% of the free
  allowance (4,500 of Bright Data's 5,000), never above the allowance:
  Bright Data doesn't stop at the free tier by itself (usage past it is
  charged, and an unpaid balance suspends the account), so Sluice stops
  first. A Reddit poll asks for at most the records left.
- Reaching a cap is the channel's error (`last_error`, e.g. "Monthly
  data-provider spend cap reached ($1.99 of $2.00): Sluice stops calling
  paid providers until the 1st, or raise the cap in Settings → Data
  providers") and the
  channel's next check is the 1st of next month (00:00 UTC); raising the
  cap or adding a key checks waiting channels again soon.

Months are calendar months in UTC. Every call (polls, previews, tests,
failures included) is a row of usage: broker, SKU, purpose (`poll`,
`preview`, `test`), channel, items returned, records billed, cost.

#### Routes

| Route | |
|---|---|
| `GET /brokers` | providers, keys set, caps, this month's usage, the platform → provider choice |
| `PUT /brokers` | set keys, caps, preferences |
| `POST /brokers/{id}/test` | check a key: the account (free), then one cheap call |
| `GET /brokers/usage?limit=50` | this month's totals by provider and the last calls |
| `GET /brokers/plan` | the [Reddit budget plan](#the-reddit-budget-plan) of the user's channels |
| `POST /brokers/plan {spec}` | the plan with a Reddit spec (from lookup or preview) added last |
| `GET /media/{token}` | a [media copy](#media-copies) |
| `POST /channels/{id}/reactivate` | see [Reddit](#reddit) |
| `POST /entries/{id}/media/refresh` | poll the entry's channel now (one call) to renew expired media addresses: `{entry, error}` |

`GET /brokers`:

```json
{"notice": "You supply your own key and pay the provider directly. …",
 "month": "2026-12", "spend_cap_usd": 2.0, "spent_usd": 0.0312,
 "brokers": [
   {"id": "anyapi", "name": "AnyAPI", "homepage": "https://getanyapi.com",
    "signup_url": "https://getanyapi.com/sign-up", "docs_url": "…", "key_help": "…",
    "billing": "paid", "pricing": "Prepaid wallet, …",
    "allowance": {"type": "one_time_usd", "usd": 0.1}, "usd_per_record": null,
    "capabilities": [{"platform": "instagram", "operation": "user_posts", "sku": "instagram.user_posts", "est_cost_usd": 0.0032, "items_per_call": 12}, …],
    "key_set": true,
    "usage": {"calls": 12, "errors": 0, "items": 140, "records": 0, "cost_usd": 0.0312},
    "record_cap": null, "records_left": null},
   {"id": "brightdata", "billing": "free_tier",
    "allowance": {"type": "records_per_month", "records": 5000}, "usd_per_record": 0.0015,
    "key_set": false, "record_cap": 4500, "records_left": 4500, …}],
 "platforms": [{"platform": "instagram", "name": "Instagram", "broker": "anyapi", "preference": "auto", "offered_by": ["anyapi"]}, …]}
```

Keys are never returned: `key_set` says whether one is stored (they are
kept like the other integration secrets, in the database).

`PUT /brokers` takes any of (absent keys are left as they are; everything
is validated before anything changes, 400 otherwise):

```json
{"keys": {"anyapi": "ak_…", "brightdata": null},
 "spend_cap_usd": 5,
 "record_caps": {"brightdata": 3000},
 "preferences": {"reddit": "brightdata", "instagram": "auto"}}
```

`null` removes a key or returns a cap to its default. `spend_cap_usd` is
0–1000; a record cap can't be above the provider's free allowance. Answers
`GET /brokers`.

`POST /brokers/{id}/test` (409 without a key) reads the account (AnyAPI's
`/v1/balance`, free; a run-only key can't, which isn't an error; Bright
Data's free-tier status) and, for AnyAPI, makes the cheapest call there
is, NASA's Instagram profile (about $0.0002, counted as usage `test`):

```json
{"ok": true, "broker": "anyapi", "account": {"balance_usd": 4.87, "free_remaining": null, "detail": null},
 "request": "Instagram profile @nasa", "est_cost_usd": 0.002,
 "summary": "@nasa (NASA), 97400000 followers", "cost_usd": 0.00023, "items": 1, "provider": "…"}
```

`ok: false` with `error` when the key is refused, the wallet is empty, etc.

#### Adding and polling

`POST /channels/lookup` recognises `instagram.com/<user>`, `ig:<user>`,
`@user on instagram`, `tiktok.com/@<user>`, `tt:<user>`, `@user on
tiktok`, and (as before) `r/<sub>`, `reddit.com/r/<sub>`, … Their
candidates carry

```json
"provider": {"platform": "instagram", "available": true, "broker": "anyapi", "broker_name": "AnyAPI",
             "billing": "paid", "est_cost_usd": 0.0032, "settings_path": "/settings/providers"}
```

With `available: false` (no key), `notice` explains that a data provider
is needed and `notice_link` is `/settings/providers`; the candidate is
still listed (Instagram, TikTok) so a client can show what was understood.
Preview and subscribe then answer 422.

**A preview makes one real call** (paid, or records off the free tier),
counted as usage `preview`; its `warnings` say what it cost. A
subscription right after reuses the preview's posts (no second call).
Previews through a provider may take up to 150 s (Bright Data's scrapes
can be asynchronous).

Polling defaults: Instagram and TikTok every **6 hours** (one call, the
latest posts); Reddit as the [plan](#the-reddit-budget-plan) says.
`interval_hours` in the config (hours, `PATCH /channels/{id}`; taken
between 1 and 720) overrides the default. A provider's error (bad key, empty wallet, rate limit) is the
channel's `last_error`; a refused key or empty wallet waits at least 6 hours.

Entries: Instagram and TikTok posts are social posts (no title; author
`display name`, `author_handle` `@user`, `author_avatar`), `url` the post.
Their `extra`:

```json
{"type": "instagram_post", "id": "…", "shortcode": "…", "username": "nasa", "display_name": "NASA", "verified": true,
 "product_type": "carousel_container", "is_reel": false,
 "media": [{"type": "photo", "url": "/api/v1/media/…", "video_url": null, "width": 1080, "height": 1350, "duration": null},
           {"type": "video", "url": "/api/v1/media/…", "video_url": "https://…", "video_remote": true, "video_expires_at": "…"}],
 "likes": 5000, "comments": 40, "views": null, "hashtags": ["JWST"], "mentions": [], "tagged_users": [],
 "pinned": false, "duration": null, "alt_text": null, "sound": null}
{"type": "tiktok_video", "id": "…", "username": "nasa", "display_name": "NASA", "verified": true,
 "cover": "/api/v1/media/…", "video_url": "/api/v1/media/…", "duration": 6,
 "views": 9400000, "likes": …, "comments": …, "shares": …, "saves": …,
 "sound": {"title": "Clair de Lune", "author": "NASA"}, "pinned": false, "hashtags": []}
{"type": "reddit_post", "id": "…", "subreddit": "space", "subscribers": 26000000, "flair": "Image",
 "score": 18000, "upvote_ratio": 0.97, "num_comments": 900, "permalink": "https://www.reddit.com/r/space/comments/…",
 "link_url": null, "domain": null, "selftext": "…", "media": [{"type": "photo", "url": "/api/v1/media/…", …}]}
```

Captions become HTML with `#hashtags` and `@mentions` linked to the
platform; Reddit self-text is markdown rendered to HTML. Reddit posts keep
their titles; `link_url` is set for link posts (to an article), `url` is
the Reddit post. NSFW Reddit posts are left out.

#### The Reddit budget plan

Free tiers are counted in records (posts) a month, so Sluice plans the
user's Reddit channels to fit: each channel is a subreddit, a listing
(`sort`, `timeframe` for top) and a number of posts per poll (`limit`,
default 25, at most 1,000), polled every `interval_hours` (default: hot
12 h, new 6 h, top of the hour 6 h, other tops daily). Monthly records
are `limit × polls a month` (30.44 days). When the channels don't fit the
record cap, the plan, in order:

1. polls nothing more often than daily;
2. polls slow listings less often (top of the week: every 3 days; of the
   month, year, all time: weekly);
3. lowers every channel's `limit` by the same share (to at least 10);
4. pauses the channels added last, until the rest fit.

A channel's own `interval_hours` is kept. `GET /brokers/plan`:

```json
{"broker": "brightdata", "broker_name": "Bright Data", "billing": "free_tier",
 "plan": {"budget": {"pricing": {"unit": "records"}, "monthly": 4500, "used": 0, "allowance": 5000},
          "channels": [{"channel_id": 7, "label": "r/news top of the day", "requested_limit": 300, "requested_interval_hours": 24,
                        "limit": 147, "interval_hours": 24, "requested_monthly": 9132, "monthly": 4475, "monthly_posts": 4475,
                        "paused": false, "note": "Asked for the top 300 daily (≈9,132 posts a month); planned the top 147 daily (≈4,475 posts)"}],
          "requested_monthly": 9132, "planned_monthly": 4475, "fits": false,
          "summary": "What you asked for is ≈9,132 posts a month, more than your cap of 4,500 posts (the free tier is 5,000 posts). Planned ≈4,475 posts a month: see each channel."}}
```

`POST /brokers/plan {spec}` shows the same with a channel being added, so
a client can show the projection before subscribing. With a paid
provider the budget is dollars (`{"pricing": {"unit": "usd_per_page", "usd_per_page": …, "page_size": 100}}`, the
monthly spend cap). Polls follow the plan (a paused channel's error says
so); the record and spend caps hold whatever the plan says.

#### Media copies

Instagram, TikTok and Reddit media addresses are signed and expire within
hours to days, so Sluice downloads images, video posters and avatars at
ingest, through the same private-address guard as every fetch, and keeps
them in `{SLUICE_DATA_DIR}/media/`. Videos are kept only up to 25 MB
(`SLUICE_MEDIA_VIDEO_MAX_MB`; 0 keeps none); a larger one keeps the
provider's address with `video_remote: true` and `video_expires_at`, and
`POST /entries/{id}/media/refresh` renews it (while the post is still
among the channel's latest). Each user has `SLUICE_MEDIA_MAX_MB`
(default 2048) of copies; past it the least recently viewed are removed
(down to 90%) by the daily maintenance; entries then keep working with
the provider's address, which may have expired. SVG and non-media types
are never kept.

`GET /media/{token}` serves a copy: the token (128 random bits) is the
capability, so it needs no session and works in `<img>`/`<video>`; Range
requests are answered (206), with the stored type, `nosniff`, a `sandbox`
CSP and `Cache-Control: private, max-age=2592000, immutable`. Unknown
tokens are 404.

### Newsletters by email

Newsletters can be received by email (paid Substack posts arrive in full
only that way). A transport (the Cloudflare Email Worker in
[deploy/cloudflare-email-worker](../deploy/cloudflare-email-worker/README.md))
POSTs each raw message to Sluice.

| Route | |
|---|---|
| `POST /inbound/email` | one raw RFC 822 message. Auth: `Authorization: Bearer <inbound secret>` (not an API token). Optional `X-Sluice-Recipient: <address it was sent to>` |
| `GET /newsletters` | `{configured, address_hint, inbound_url, secret_created_at, last_received_at, channels: [channel...], recent_notices: [{id, kind, subject, from_name, from_address, received_at}]}` |
| `POST /newsletters/secret` | creates or replaces the inbound secret: `201 {"secret": "sli_...", "inbound_url"}`. Shown once; the old secret stops working |
| `GET /newsletters/notices/{id}` | one notice with its `content` (sanitised HTML) and `message_id` |
| `DELETE /newsletters/notices/{id}` | 204 |

**Inbound.** The body is the message as received (`Content-Type:
message/rfc822`; `application/octet-stream`, `text/plain` or none are
accepted too, anything else is 415), at most 10 MB (413 beyond, checked
from `Content-Length` and while reading). The secret is looked up by its
SHA-256 (stored like API tokens) and compared in constant time; a missing
or wrong secret is 401, and ten failures from one client address within
15 minutes block it for 15 minutes (429). A user can receive 300 messages
an hour (429 beyond). Answers:

- `201 {"status": "stored", "channel_id", "entry_id", "new_channel"}`
- `200 {"status": "duplicate", "channel_id", "entry_id"}`: that channel already has this Message-ID (retries are harmless)
- `200 {"status": "notice", "notice_id"}`: a confirmation, welcome or sign-in mail (`notice_id` null if already stored)
- `200 {"status": "ignored", "channel_id"}`: the sender's channel is disabled
- `400` empty body, `422` not an email message

**Channels.** Each sender is a channel of type `newsletter`, identified by
the List-Id, else the From address (`url` is
`sluice:newsletter/<list-id or address>`). The first email from a sender
creates it, subscribed, in the Feed titled "Newsletters" if there is one,
else in the first Feed; its title is the List-Id's name, else the From
name; `site_url` is the post's web host (else the sender's domain), and
its icon is looked up from there. Deleting the channel doesn't unsubscribe
you: the next email creates it again (disable it to drop mail, or
unsubscribe at the sender).

**Entries.** `guid` is the Message-ID (or `sha256:<hash>` of the message
when it has none), `title` the subject, `author` the From name,
`published_at` the Date header (never later than now). `url` is the post's
web address when the email says where: an http `List-Post` header, the
HTML's canonical link or `og:url`, a "View in browser"/"Read online" link,
or a post link (`/p/<slug>`, `open.substack.com/pub/<name>/p/<slug>`).
Otherwise it is `sluice:email/<hash>`, which apps should not try to open.
The HTML part is used (else the text part, as paragraphs with links), and
cleaned before the usual sanitiser: tracking pixels are removed (1×1 or
hidden images, known open trackers), links whose destination is readable
from the link (Substack's `substack.com/redirect/2/...`, a redirector's
`url=`) point at the destination, `utm_*` parameters and Substack sign-in
`token`s are dropped, "Unsubscribe" links are taken out, and a footer
names the sender, with a "Manage subscription" link (the email's own, else
the List-Unsubscribe address). Those links are personal to the recipient:
fine in your own reader, not something to share.

**Dedup.** Entries go through the usual pipeline (rules, AI triage). When
the same post is already in another channel (same canonical URL, or the
same title within the dedup window), e.g. the Substack's RSS teaser, the
email wins: the earlier entry is marked `removed` with `duplicate_of` the
email's entry, unless it was already read, starred or saved (then both
stay). A feed item arriving after the email is the duplicate, as usual.

**Notices.** Mails whose subject reads like a subscription confirmation
("Confirm your subscription", "Please verify your email"), a welcome
("Welcome to ...", "You're subscribed") or a sign-in code/link are kept in
a notice list (the newest 50) instead of becoming entries, so the user can
open them and click the link.

### Dashboard cards

A **card channel** shows a live card instead of a pile of posts: the
weather, markets, an almanac (sun, moon, tides), your day's calendar, or
your teams' scores. It is configured, not discovered: create it with
`POST /cards`. Its `channel_type` is `weather`, `markets`, `sky`,
`calendar` or `scores`; it is polled like any channel and sits in Feeds
like any other (`brand` is `web`; `url` is an identity such as
`sluice:card/weather/29.9547,-90.0751`, not an address).

| Route | Body | Result |
|---|---|---|
| `POST /cards` | `{type, config, ics_url?, feed_ids?, weight?, title?}` | 201 channel; the first card is made right away (a failure is recorded on the channel as `last_error` and retried). 409 `{error, channel_id}` if you already have the same card (same place, same symbols, same teams) |
| `POST /cards/preview` | as `POST /cards` | `{type, title, config, items: [{type, period, title, data, expires_at, html}], warnings}`: the card fetched now, nothing stored |
| `POST /cards/geocode` | `{q}` (`New Orleans`, `Paris, France`, `Springfield, IL`) | `{results: [{name, lat, lon, country, country_code, admin1, timezone, population}]}` (Open-Meteo's geocoder; only the text is sent) |
| `POST /cards/symbols` | `{symbols: [{symbol, kind}]}` | `{results: [quote + {ok, id}]}`: each symbol checked with its source (a coin's CoinGecko `id` is filled in) |
| `POST /cards/coins` | `{q}` | `{results: [{id, name, symbol, market_cap_rank}]}` (CoinGecko search) |
| `POST /cards/teams` | `{q}` | `{results: [{team_id, name, league, sport, location}]}` (TheSportsDB) |
| `GET`/`PUT /cards/integrations` | `{finnhub_api_key?, alphavantage_api_key?, thesportsdb_api_key?}` (string, or `null` to remove) | `{finnhub_api_key_set, alphavantage_api_key_set, thesportsdb_api_key_set}`; keys are never returned |

`PATCH /channels/{id} {config}` changes a card's settings as for typed
channels (merged; `null` removes a key) and refreshes it; for a calendar
`{"config": {"ics_url": "..."}}` replaces its address.

**Configs** (`config` of `POST /cards`, the channel's `config` after):

| Type | `config` | Refreshed |
|---|---|---|
| `weather` | `{location: {name, lat, lon, country?, country_code?, admin1?, timezone?}, units: imperial\|metric (default imperial; apps pick from the locale), alerts: true}` | every 30 minutes; a new card each local day |
| `markets` | `{symbols: [{symbol, kind: stock\|index\|crypto\|fx, label?}], close_post: false}` (1–20 symbols; `EURUSD` for fx; `BTC` for crypto) | every 15 minutes while US markets are open, 30 in pre-market, after hours and for crypto/fx, then once after the close; a new card each trading day |
| `sky` | `{location, tides: true}`; `tide_station` (nearest NOAA station within 60 km) is filled in | once a day, just after local midnight |
| `calendar` | `{days_ahead: 1 (1–7), timezone (IANA; default the calendar's own, else UTC), hour: 5}` plus `ics_url` (top level) | hourly; today's card from `hour` (local) on |
| `scores` | `{teams: [{league, team_id, name, sport?}], timezone}` (up to 12; ids from `/cards/teams`) | hourly; every 10 minutes around game time |

`location` comes from `/cards/geocode` as picked. Weather and tides
send the place's coordinates to their sources: that's inherent to a
forecast (apps should say so).

**Entries.** Each card is an entry with a readable HTML `content` (a
table or a list, with the sources' attribution) for Miniflux and Google
Reader clients, plus, in the native API, `card`:

```json
"card": {"type": "weather", "period": "2026-12-22", "updated_at": "...",
         "expires_at": "2026-12-23T06:00:00.000Z", "data": {...}}
```

- One card per period (`weather:2026-12-22`, `markets:2026-12-22`...),
  **updated in place**: a refresh changes the same entry's `title`,
  `content` and `card.data`, which bumps `changed_at` (and `GET /sync`
  sends it again) but keeps its read state. A new period's card arrives
  unread. With `close_post: true` the markets card is marked unread again
  when the close is final (its title becomes "Markets at the close: ...").
- `expires_at`: when the card stops being current (the end of its local
  day; for markets 4:00 New York time on the next trading day, so a
  weekend shows Friday's close).
- **Severe weather alerts** (US locations, `alerts: true`) are separate
  entries of type `weather_alert`, unread when they arrive, one per alert
  event (NWS updates of the same event, by its VTEC code, update the entry
  in place); they expire when the alert ends, or as soon as NWS stops
  listing it. Only `Severe`/`Extreme` alerts and warnings are kept. The
  weather card's `data.alerts` lists the active ones.
- Cards skip the feed pipeline (dedup, rules, full text, AI triage).
  Retention applies as usual.

**In a Feed's stream**, cards aren't composed with the posts. The first
page (no `cursor`) carries the Feed's **current** cards in `cards`:
the newest unexpired card of each card channel and type, with alerts
first, then in membership order. Pages after the first have `"cards":
[]`; cards of past periods never appear in streams (they stay in `GET
/entries?channel_id=`). Card channels have no share of the Feed: their
weights change nothing, and the Feed preview ignores them.

**`data` by type** (all times local to the place as `YYYY-MM-DDTHH:MM`,
unless noted; numbers may be `null` when a source has none):

- `weather`: `{location: {name, label, lat, lon, country, timezone},
  units, temp_unit, wind_unit, precip_unit, current: {time, temp,
  feels_like, humidity, code, condition, icon, is_day, wind_speed,
  wind_dir, precip}, today: daily row, hourly: [{time, temp, precip_prob,
  code, icon}] (next 24 h), daily: [{date, high, low, code, condition,
  icon, precip_sum, precip_prob, wind_max, sunrise, sunset, uv_max}] (7
  days), air: {aqi, scale: us|european, category, pm2_5, uv_index,
  uv_category} or null, alerts: [{id, event, severity, headline, ends}],
  attribution: {text, url}}`. `icon` is one of `clear`, `partly`,
  `cloudy`, `fog`, `drizzle`, `rain`, `freezing`, `snow`, `showers`,
  `thunder` (`code` is the WMO weather code).
- `weather_alert`: `{event, severity, urgency, certainty, headline,
  description, instruction, area, sender, onset, ends (RFC 3339),
  location, source}`.
- `markets`: `{date (trading day), session: pre|open|after|closed,
  session_text, final, as_of, updated_text, disclaimer, attribution:
  [{text, url}], quotes: [{symbol, label, kind, price, change,
  change_pct, change_basis: day|24h, open, high, low, prev_close,
  currency, time, spark: [numbers], spark_kind: intraday|7d|30d, source,
  proxy?, proxy_note?, error?, error_text?}]}`. `error: "needs_key"`
  means stocks need a key (see below). Show `disclaimer` ("Delayed data.
  Not investment advice.").
- `sky`: `{date, location, sun: {sunrise, sunset, solar_noon, dawn,
  dusk, golden_morning: {start, end}, golden_evening, daylight_minutes,
  daylight_change_seconds, max_elevation}, moon: {phase (0 new, 0.5
  full), illumination, name, age_days, next_full, next_new}, tides:
  {station: {id, name, distance_km}, datum, unit, events: [{time, type:
  high|low, height}], source} or null}`. Sunrise, twilight and golden
  hours (sun between 6° below and 6° above the horizon) are computed with
  NOAA's solar formulas, moon phases with Meeus's algorithms.
- `calendar`: `{date, timezone, calendar (its name), days: [{date,
  events: [{title, location, all_day, start, end, continues,
  continues_after}]}]}`; all-day events have dates as `start`/`end`
  (inclusive). Recurring events are expanded in their own time zone
  (EXDATE, RDATE and RECURRENCE-ID overrides honoured; cancelled events
  left out); Windows zone names from Outlook are understood.
- `scores`: `{date, timezone, teams, today: [game], recent: [game]
  (finished in the last 7 days), upcoming: [game], attribution}`, a game
  being `{id, team_id, team, league, event, home, away, home_score,
  away_score, is_home, status, finished, result: W|L|T|null, start (RFC
  3339), local_start, venue}`.

**Secrets.** A calendar's `ics_url` (Google's "secret address", Apple's
and Outlook's published links) is stored apart from the channel (never in
`config`, `url`, sync, OPML or the compatibility APIs) and is never
returned or logged; `config` only says `ics_url_set: true` and its
`ics_host`. Errors name the host only. Sluice has no encryption at rest,
so the address is as safe as the database file. Integration keys are
kept the same way as Reddit's client id.

**Sources and their terms.** Sluice identifies itself to every source as
`Sluice/<version> (self-hosted feed reader; dashboard cards)` and sends
nothing about you beyond what the query needs (coordinates, a symbol, a
team id). Requests to each host are spaced out (CoinGecko 7 s apart,
TheSportsDB 2.5 s, Finnhub 1.1 s).

- Weather: [Open-Meteo](https://open-meteo.com/) (forecast, air
  quality, geocoding), free for non-commercial use without a key (under
  10 000 calls a day), CC BY 4.0: cards carry "Weather data by
  Open-Meteo.com" with a link. Alerts: [api.weather.gov](https://www.weather.gov/documentation/services-web-api)
  (free; requires a User-Agent).
- Markets: crypto from [CoinGecko](https://www.coingecko.com/)'s public
  API ("Data provided by CoinGecko" in the card), fx from
  [Frankfurter](https://frankfurter.dev/) (ECB reference rates, no key).
  **Stocks and indexes need your own free key**: no free, keyless source
  allows this (Stooq's CSV quotes are gone and its downloads sit behind a
  bot check; Yahoo's and Nasdaq's endpoints aren't public APIs). With a
  [Finnhub](https://finnhub.io/) key: quotes every 15 minutes and an
  intraday line built from them; with an [Alpha Vantage](https://www.alphavantage.co/)
  key (25 requests a day): daily closes once per trading day and after
  the close, with a 30-day line. Indexes are shown through the ETF that
  tracks them (S&P 500 as SPY, Dow as DIA, Nasdaq-100 as QQQ, Russell 2000
  as IWM), which the card says. Market hours follow NYSE's calendar
  (holidays and early closes by rule; unscheduled closures aren't known).
- Tides: [NOAA CO-OPS](https://tidesandcurrents.noaa.gov/) predictions
  (high/low, feet above MLLW, station local time).
- Scores: [TheSportsDB](https://www.thesportsdb.com/)'s free key, meant
  for development and personal testing (30 requests a minute), gives each
  team's last and next game; live scores are premium, so results show
  once a game is over. Set your own key in `/cards/integrations` for more.
  Team artwork isn't used.

### Event channels

An **event channel** posts when something happens: a watched page
changes, a product's price drops, a service sends a webhook, a project
releases a version, an earthquake is reported. Like cards it is
configured rather than discovered (`POST /events`), but its posts are
ordinary posts in Feeds. Its `channel_type` is `page_watch`, `price`,
`webhook`, `releases` or `earthquakes`; `url` is an identity such as
`sluice:event/releases/crates/serde`, not an address.

| Route | Body | Result |
|---|---|---|
| `POST /events/recognize` | `{input}` | `{suggestions: [{type, label, description, config, rank}]}`, best first, nothing fetched: a crates.io, npm, PyPI, Docker Hub, GHCR, GitHub, GitLab or Codeberg address (or `crate:serde`, `npm:react`, `pypi:requests`, `docker:nginx`, `ghcr:owner/image`) offers `releases`; a product-looking address offers `price`; any address offers `page_watch`; `earthquakes` and `webhook` name their kinds. Apps show these next to `/channels/lookup`'s candidates |
| `POST /events/preview` | `{type, config}` | `{type, title, config, items: [{type, guid, title, url, html, data, published, notable}], warnings}`: the first check run now, nothing stored. `config` comes back validated and normalised; `title` is a good channel title (the page's or product's) |
| `POST /events` | `{type, config, feed_ids?, weight?, title?}` | 201 channel, first check done (a failure is recorded as `last_error` and retried). A webhook channel's answer adds `webhook: {path, url, token}` (`url` only when `SLUICE_BASE_URL` is set). 409 `{error, channel_id}` when you already follow the same thing |
| `POST /events/{id}/webhook` | | `{path, url, token}`: a new address for a webhook channel; the old one stops working at once |
| `GET /events/{id}/history` | | a price channel's `{title, currency, since, source, points: [{at, price?, available?}]}` (up to 400 points: each change, and at least one a day) |
| `GET`/`PUT /events/integrations` | `{github_token?, keepa_api_key?}` (string, or `null` to remove) | `{github_token_set, keepa_api_key_set}`; keys are never returned |
| `POST`/`PUT /hooks/{id}/{token}` | any payload (see below) | **unauthenticated**: 202 `{ok: true}`; 404 for any unknown id or token; 400 unreadable payload; 413 over 64 KiB; 429 (`Retry-After`) over 20 a minute or the channel's `max_per_hour` |

`PATCH /channels/{id} {config}` changes an event channel's settings
(merged; `null` removes a key), validates them and checks again. Pointing
it at something else (another page, product or package) starts its
history over.

**Configs:**

| Type | `config` | Checked |
|---|---|---|
| `page_watch` | `{url, selector?: CSS, main_content: true, interval_minutes: 60 (5–10080), ignore?: [text], match_text?, match_when: appears\|disappears\|either, match_regex: false}` | every `interval_minutes` |
| `price` | `{url, notify_any_drop: true, target_price?, drop_percent?, notify_back_in_stock: true, interval_minutes: 360 (60–10080)}` | every `interval_minutes` |
| `webhook` | `{max_per_hour: 60 (1–600)}`; `token_set` is set by the server | never: posts arrive |
| `releases` | `{source: github\|gitlab\|codeberg\|dockerhub\|ghcr\|npm\|crates\|pypi, name, track: releases\|tags (forges), include_prereleases: false, tag_pattern?: regex (images), interval_minutes: 180 (15–10080)}` | every `interval_minutes` |
| `earthquakes` | `{min_magnitude: 4.5, significant_only: false, area?: {name, lat, lon, radius_km}, interval_minutes: 10 (5–1440)}` (`area` from `/cards/geocode`) | every `interval_minutes` |

`name` is `owner/repo` (GitHub, Codeberg), `group/project` (GitLab), a
package (`serde`, `@sveltejs/kit`, `requests`) or an image
(`library/nginx`, `grafana/grafana`, `home-assistant/home-assistant` on
GHCR); a pasted address is reduced to the name.

**Entries.** Each post carries `card` (as dashboard cards do) with its
`type` and `data`, plus a readable HTML `content` for every client.
Posts with an existing guid are updated in place:

| `card.type` | Posted | `data` |
|---|---|---|
| `page_change` | first check: a baseline (`baseline: true`, `excerpt`); then each change (or, with `match_text`, when it appears/disappears) | `{url, page_title, selector, added: [line], removed: [line], added_count, removed_count, match_text, matched, checked_at}` |
| `price` | one tracker post per channel (guid `price:tracker`), updated in place on every check, never marked unread again | `{url, title, image, price, previous_price, currency, available, source: json-ld\|microdata\|meta\|shopify\|amazon\|keepa, history: [{at, price, available}] (last 120), stats: {low, high, points}, target_price, drop_percent, since, checked_at}` |
| `price_drop` | a drop that meets a rule, or back in stock | as `price`, plus `reasons: [drop\|drop_percent\|target\|back_in_stock]` |
| `release` | each version newer than the newest seen (the first check: the current latest) | `{source, source_label, name, version, release_name, previous_version, prerelease, published, project_url, has_notes, about}`; release notes (markdown, sanitised) are in `content` |
| `earthquake` | each quake (a first check: the newest five); a USGS revision updates it, unread again when the magnitude rises 0.3+, a PAGER alert appears or rises, or a tsunami flag appears | `{id, mag, mag_type, place, time, updated, lat, lon, depth_km, tsunami, felt, cdi, mmi, alert: green\|yellow\|orange\|red, sig, status, url, distance_km, away, map_image (USGS ShakeMap, strong quakes only), revised}` |
| `webhook` | each accepted POST | `{format, priority (1–5), tags, alarm, url, received_at}`; marked notable at priority 4+ or for an alarm (alert firing, monitor down, workflow failed) |

**Page watcher.** Without a selector, `main_content` reads `<main>`,
`[role=main]`, the largest `<article>`... and leaves out navigation,
headers, footers, asides and forms. Before comparing, every line drops
clock times, ISO timestamps, "5 minutes ago", view/comment/like
counters, copyright years and long letter-and-digit tokens (nonces,
hashes, session ids), and whitespace is collapsed; `ignore` adds your own
(text, or regexes with `match_regex`). Pages built entirely by JavaScript
have no text to read: try a selector or another address.

**Price tracker.** Read in order: a Shopify `/products/<handle>` address
from the store's `/products/<handle>.json`; Amazon through Keepa when a
Keepa key is set (a paid service, about €49 a month and up for API access;
each check costs one token); then the page's schema.org JSON-LD
`Product`/`offers` (lowest in-stock offer), microdata (`itemprop=price`),
OpenGraph/product meta (`product:price:amount`), and Amazon's own price
markup. Sluice fetches as itself and **does not get around bot
protection**: a robot check, a Cloudflare challenge or a 403/429 wall
fails the check with a clear `last_error` ("Amazon blocked this check;
try again later. Last known price: $262.95 (2026-12-22)."), keeps the
history, and asks again no sooner than in three hours. In testing
(December 2026) Amazon served Sluice's own client a "continue shopping"
interstitial (curl with the same user agent got the page: Amazon
fingerprints clients, and Sluice doesn't imitate a browser);
Newegg and B&H answered with a Cloudflare challenge; Best Buy never
answered; Target and Walmart pages have no price without JavaScript (or
a robot check); many Shopify storefronts rate-limit HTML pages but serve
the product JSON; smaller shops with structured data (Adafruit,
SparkFun...) work, as do pages with product microdata (Walmart's, when
it doesn't show its own robot check).

**Releases.** Only versions newer than the newest seen post (SemVer, PEP
440 and dotted versions compared numerically; `rc`, `beta`, `.dev`...
are prereleases, left out unless `include_prereleases`). GitHub is read
through its REST API with `If-None-Match` (a 304 doesn't count against
GitHub's 60 requests an hour per address without a token; set
`github_token` for 5,000); GitLab and Codeberg through theirs; Docker Hub
tags (newest 100) and GHCR tags (an anonymous pull token; up to 10 pages)
are filtered by `tag_pattern`, by default plain versions
(`^v?\d+(\.\d+){1,3}$`, so `1.27.3` but not `1.27-alpine` or `latest`);
npm reads its dist-tags (`latest`, plus `next`/`beta`... with
prereleases); crates.io (at most one request a second, as its crawler
policy asks) and PyPI leave out yanked versions. The older `github`
channel type (Atom feeds of releases, tags or commits) is unchanged.

**Earthquakes.** USGS real-time GeoJSON (public domain): the smallest
past-day feed covering `min_magnitude` (`significant_week` for
`significant_only`), with `area` filtered by distance.

**Webhooks.** The address is `/api/v1/hooks/{channel_id}/{token}`. The
token (`slh_` + 43 characters) is shown once, when the channel is made or
the address replaced; only its SHA-256 is stored, compared in constant
time. Headers other than those listed below are ignored and none are
logged; the request log shows `/api/v1/hooks/…` without the token.
Payloads:

- JSON: ntfy (`{topic, title, message, priority, tags, click, markdown}`),
  Gotify (`{title, message, priority, extras}`), Home Assistant's RESTful
  notify (`{message, title?, data?: {url}}`), GitHub webhooks (by
  `X-GitHub-Event`: push, release, workflow_run, workflow_job, check_run,
  issues, pull_request, issue_comment, star, ping), Uptime Kuma
  (`{heartbeat, monitor, msg}`), Alertmanager and Grafana (`{status,
  alerts: [...]}`); anything else by its `title`/`subject`/`name`,
  `message`/`body`/`text`/`description` and `url`/`link` fields, else
  pretty-printed.
- `application/x-www-form-urlencoded`: the same field names.
- Plain text: the body is the message; ntfy's headers (`Title`,
  `Priority`, `Tags`, `Click`, `Markdown`, or with `X-`) fill in the rest.

```sh
curl -d "Backup finished in 4 minutes" -H "Title: Backup done" \
  https://sluice.example/api/v1/hooks/42/slh_...
```

Home Assistant (`configuration.yaml`):

```yaml
notify:
  - platform: rest
    name: sluice
    resource: https://sluice.example/api/v1/hooks/42/slh_...
    method: POST_JSON
    title_param_name: title
    message_param_name: message
```

### World News

A channel of type `worldnews` reads a curated set of reputable outlets'
public RSS feeds, groups the articles of different outlets about the same
event into **stories**, and emits **one entry per story**, updated in place
as more outlets report. Add it with the lookup input `world news`, or with
a spec `{"config": {"kind": "worldnews", "config": {}}}`.

**Settings** (`config`, every key optional; defaults shown):

```json
{"regions": ["world", "us"], "sources": null, "custom_sources": [],
 "min_outlets_for_top": 3, "min_outlets": 2, "summarize": true, "home_region": "us"}
```

- `regions`: which regional feed of each outlet to read: `world`
  (international), `us` (US national), `politics` (US politics).
- `sources`: catalogue outlet ids; `null` reads the default set.
  `custom_sources`: extra feeds `[{name, url, region, country?}]`.
- `min_outlets`: a story gets an entry once this many outlets cover it (1:
  every article right away). Single-outlet stories are otherwise kept
  (they may be joined later) but not shown.
- `min_outlets_for_top`: a story covered by this many outlets is a top
  story.
- `summarize`: with an AI endpoint configured, write a synthesis of every
  outlet's coverage (see below).
- `home_region`: stories carried by this region's feeds (`us` includes
  `politics`) weigh more.

**Outlets.** `GET /worldnews/outlets` returns the catalogue
(`server/catalog/worldnews.json`, compiled in): `{outlets: [{id, name,
homepage, country, default, feeds: {region: url}, notes}], regions,
defaults}`. Default outlets (every feed checked live on 2026-12-22): BBC
News, NPR, PBS NewsHour, UPI, The Guardian, Al Jazeera, Deutsche Welle,
France 24, ABC News, CBS News, NBC News, Fox News, The Hill, The Christian
Science Monitor, Sky News, CBC News. Optional: AP via a Google News search
feed (Google News RSS is for personal, non-commercial use: fine for a
personal self-hosted reader, off by default), The New York Times, The
Washington Post, Politico, Washington Examiner, New York Post, Euronews,
South China Morning Post, The Times of India. Reuters and AP publish no RSS;
CNN's, WSJ's and NHK's feeds are stale and left out. All feeds are fetched
on every poll; one failing feed doesn't fail the channel.

**Clustering.** Each article is reduced to its title tokens, all tokens
(title and description; stop words and news filler such as "live",
"update" removed; neighbouring pairs such as "red cross" added), capitalised
phrases (named entities) and links. Tokens are weighted by how rare they are
among the articles of the last 48 hours. Two articles' similarity combines
title overlap, overall overlap, shared entities and the total weight of the
rare tokens they share, fading from 12 to 48 hours apart; the same address,
or two outlets citing the same rare link, is the same story. A new article
joins the story holding its most similar article at 0.40 or more; an article
similar at 0.55 to a second story merges the two. Stories whose overall
profiles match are merged after each poll, and a lone article that came
before its story's others joins it. Round-ups ("News Wrap", "... and more
top headlines") join nothing. With an AI endpoint, an article only
borderline-similar (0.26 to 0.40) to its best story is settled by one
"same event? yes/no" call, at most 4 per poll. Articles of one outlet count
for less against each other (shared boilerplate).

**Importance and prominence.**

```text
importance = (outlets + 0.5 × velocity) × (1 + 0.35 × home_share) × 0.5^(hours since the newest article / 12)
```

`outlets` is the number of distinct outlets, `velocity` how many reported
within 3 hours of the first article, `home_share` the share of outlets that
carried it in a home-region feed. A story is a **top story** when `outlets
≥ min_outlets_for_top`, or on a velocity spike (`velocity ≥ max(3, ¾ ×
min_outlets_for_top)`). Its entry's `prominence` is 3 while the newest
article is under 12 hours old, then 2 until 24 hours, then 1; any other
story of two or more outlets has 1. At most the 6 most important stories
of a channel have prominence 2 or more at once (the rest get 1).

**Entries.** One per story with at least `min_outlets` outlets, guid
`story:<id>`. `title` is the clearest headline (the article most similar
to the others, avoiding live pages and questions) or the AI's neutral
headline; `url` that article's; `author` e.g. "BBC News, NPR and 4 more";
`published_at` the newest article's time (so a developing story moves up);
`engagement` the outlet count. `content` (built by Sluice, every link to an
outlet's article): the AI synthesis when there is one, else the lead
article's description and "Also covered by: ..." links; then a "Coverage"
list of every outlet's headline and link. AI triage skips these entries.
The entry is updated in place, never duplicated; when two stories merge,
the newer one's entry is removed as a duplicate of the other (`also_in`).
Stories not updated for 7 days are forgotten (their entries stay, without
`story`).

```json
{"id": 4021, "title": "Six members of Maradona's medical team guilty of contributing to his death",
 "author": "France 24, The Guardian and 4 more", "prominence": 3, "engagement": 6,
 "story": {"id": 77, "outlets_count": 6, "developing": true, "update_count": 2,
           "first_seen_at": "...", "updated_at": "...", "regions": ["world"],
           "importance": 6.7, "summarized": true,
           "outlets": [{"name": "BBC News", "outlet_id": "bbc", "url": "https://www.bbc.com/news/...",
                        "title": "...", "published_at": "...", "region": "world", "entry_id": null}]}}
```

`story.outlets` lists every article, oldest first; `entry_id` is set when
the same article is stored in another of your channels (open it in the
reader). `developing` is true when more outlets reported after the entry
was created, within the last 12 hours.

**Briefings and digests.** Briefings and catch-ups rank top stories first:
an entry's `prominence` adds 20 per level from 2 (so a top story outranks a
post three channels carried) and 5 at 1, and candidates are picked by
prominence first. A World News channel in digest mode is digested like any
other; a story entry already covered by a digest stays there when it is
updated later (it is updated in place, not posted again).

**AI.** With an endpoint configured and `summarize` on, the summary model
writes a headline and a synthesis of each story of two or more outlets from
every outlet's headline and description: concrete facts (who, what, where,
when, numbers), disagreements between outlets noted, no opinion. At most 3
syntheses a poll, most important stories first; a story is synthesised
again when it gains articles. Calls count against the daily limit; when it
is reached, or without AI, stories keep the plain content above. Subscribing
stores the first stories without the AI (so it answers quickly) and checks
the channel again two minutes later, when the syntheses are written.

### Composed Feed stream

`GET /api/v1/feeds/{id}/stream?limit=50` returns the first page of the
Feed's timeline, composed from its settings and memberships:

```json
{"entries": [entry, ...], "skipped": 3, "cursor": "AQAAAAB...", "done": false, "cards": [entry, ...]}
```

- `entries` are full entry objects, read ones included (with `status:
  "read"`; hide them in the client if you want). Removed entries (filtered,
  duplicates) never appear.
- `use_proportions: false` is every entry of every channel, newest first.
  Otherwise each channel gets its `weight` share: `order` interleaves the
  channels (`chronological`; `diverse`: weighted rotation that pulls a post
  forward only by a few hours; `strictly_diverse`: weighted rotation
  regardless of age) and, with `allow_quantity_overflow: false`, a channel
  posting faster than its share is trimmed to it, keeping its
  highest-scoring posts. `skipped` counts the posts trimmed while
  composing this page (they are still in the channel and in
  `GET /entries`).
- **Overflow off: the quietest channel sets the pace.** Around every post,
  each channel's posting rate is measured (busy channels over ±1.5 days,
  quiet ones over as long as it takes to see their 3 nearest posts, up to
  ±14 days), and every channel is trimmed to `weight × pace`, where the
  pace is the lowest `rate / weight` of the channels present. With equal
  weights, a channel posting twice a week next to Hacker News limits HN to
  about two posts a week: the Feed's volume is set by its quietest channel
  relative to its weight. Lower that channel's weight to give the others
  more. A channel with nothing within ±14 days is dormant and constrains
  nobody (it only partially counts with less than one post's worth nearby).
- **Coverage**: Sluice only has a channel's posts since it was added, or
  since its oldest stored post if that is earlier (an API channel such as
  Hacker News comes with about two days of history, a blog with weeks).
  For older stretches the channel is assumed to have posted as it does at
  the start of its coverage, so a newly added channel paces the others'
  back catalogue right away instead of leaving them untrimmed there.
- **Overflow on: weights only interleave.** Nothing is trimmed, so over
  time each channel contributes all its posts and its share of the stream
  is its share of the posts, whatever the weights. Weights decide the
  rotation (`diverse` and `strictly_diverse`): which channel takes the next
  slot while several have posts to show, so they shape the top of the
  stream (see `share_first_50` in the [Feed preview](#feed-preview)), not
  the totals. With `chronological` they have no effect at all.
- Within the Feed, AI triage `hide` (the membership's `ai_triage`, else
  the channel's, else your setting) leaves out entries the AI judged an ad
  or low value at or above your `hide_confidence`.
- **Front page**: entries with `prominence` 2 or more (World News top
  stories) are never trimmed, whatever the channel's weight, and don't use
  up its share; within the page they appear in they come first (most
  prominent first), the rest of the page in composed order. Which entries
  a page holds doesn't depend on this (only their order within the page),
  so cursors stay deterministic: pages hold the same entries whatever the
  page size, only ordered differently inside.
- Scores: a busy channel keeps its posts with the highest `score +
  3 × ln(1 + engagement)`: engagement decides within a channel, and a boost
  rule (+10) counts like ~28× the engagement. Scores are only compared
  within a channel.
- **Cursor**: pass `cursor` from the last page to get the next; pages
  concatenate to exactly what one long request would give (up to the
  front-page order within each page). It is an opaque
  string; `null` (with `done: true`) when nothing older is left. New posts
  that arrive while scrolling appear at the top on the next first page, not
  in later pages. A cursor stays valid as long as the Feed's settings,
  channels, weights and hiding stay the same; after any of those change
  the answer is **409 `{"error": "feed changed", "reset": true}`** and the
  client should start again without a cursor. A cursor made by an earlier
  Sluice version whose composition differs gets **409 `{"error": "cursor
  from an older version", "reset": true}`**: handle every 409 with `reset:
  true` the same way. 400 for a cursor that isn't one.
- `cards`: the Feed's current dashboard cards, on the first page only
  (see [Dashboard cards](#dashboard-cards)); card channels aren't part of
  the composition.
- A Feed with no channels: `{"entries": [], "skipped": 0, "cursor": null,
  "done": true, "cards": []}`.

### Feed preview

`POST /api/v1/feeds/{id}/preview` composes the Feed's last 7 days (no
cursor) with hypothetical settings, for the app to call while the user
drags sliders. Every field is optional and falls back to the stored
setting; `weights` maps channel ids (as strings, being JSON object keys)
to weights above 0.

```json
{"use_proportions": true, "order": "diverse", "allow_quantity_overflow": false,
 "weights": {"12": 1, "15": 3}}
```

Answer:

```json
{
  "entries": [{"id": 9001, "channel_id": 12, "title": "...", "is_social": false, "published_at": "..."}],
  "per_channel": [
    {"channel_id": 12, "weight": 1.0, "share": 0.25, "share_first_50": 0.3,
     "posts_per_day_raw": 24.1, "posts_per_day_composed": 2.0,
     "posts_composed": 14, "covered_days": 7.0}
  ],
  "total_per_day": 8.0,
  "skipped": 155,
  "window_days": 1.9
}
```

`entries` are the first 30 composed (newest first). Per channel:

- `covered_days`: how much of the 7-day window Sluice has the channel's
  posts for (since it was added, or its oldest stored post if earlier;
  at least 0.25). A channel added yesterday has about 1.
- `posts_per_day_raw`: the channel's own posts in the window ÷
  `covered_days`.
- `posts_per_day_composed`: how many a day it contributes to this Feed,
  over the same window and days. It counts the composer's *expected* kept
  posts (the keep fraction summed over the channel's posts), so it moves
  smoothly with the sliders even where only one or two posts would
  actually be shown; it never exceeds `posts_per_day_raw`.
- `share`: its `posts_per_day_composed` ÷ `total_per_day`, i.e. its share
  of the Feed once settled, independent of how long each channel has been
  covered. With overflow off this follows the weights (among channels that
  post enough to fill their share); with overflow on it is the share of
  the channel's posts and does **not** follow the weights (see *Overflow
  on* above).
- `share_first_50`: its fraction of the first 50 composed items (of all
  of them if fewer). With overflow on this is where the weights show: they
  decide who gets the top slots.
- `posts_composed`: how many of its posts the composed window actually
  holds (an integer; small and jumpy for quiet Feeds).

`total_per_day` is the sum of `posts_per_day_composed`, `skipped` the
window's trimmed posts and `window_days` the shortest `covered_days` of
the Feed's channels: the period every channel has been covered, for
wording like "based on the last day". 400 for an unknown order, a weight
≤ 0 or a channel not in the Feed.

### Channel icons

Channels carry `icon_id` (a number, or null when Sluice has no icon for the
channel), in `GET /channels` and in the channel objects of `GET /sync`; a
new icon counts as a channel change for sync. Load the image from
`GET /api/v1/icons/{icon_id}`.

Sluice looks for a channel's icon after its first successful fetch and again
every 30 days: the feed's own icon or logo element, else the best
`<link rel="icon" | "shortcut icon" | "apple-touch-icon">` on the site's home
page (largest `sizes` first), else the site's `/favicon.ico`. Icons are PNG,
JPEG, GIF, ICO, WebP or SVG, at most 256 KiB, and stored once per distinct
image. Looking for one never affects the channel's refresh or its errors.

`GET /api/v1/icons/{id}` works **without a token**, so web views can load
icons with a plain `<img src>`, which can't send an `Authorization` header.
Icons aren't private, and ids are small sequential numbers, so anyone who can
reach the server can fetch any stored icon by guessing ids; nothing else is
exposed. An icon's id changes whenever its bytes do, so responses carry
`Cache-Control: public, max-age=604800, immutable`. They are also served with
`X-Content-Type-Options: nosniff` and a sandboxing `Content-Security-Policy`,
so an SVG icon can't run scripts on Sluice's origin.

### Save for later

A reading list kept apart from stars: starring says "this is good", saving
says "read this later". `POST /entries/state {ids, saved: true}` saves
entries and `saved: false` takes them off the list; reading a saved entry
leaves it saved. `GET /entries?saved=true&order=saved` lists the reading list,
most recently saved first.

- Saved entries are never removed by retention, like starred ones.
- Saving fetches the full article in the background (when the entry
  doesn't have it yet), so the entry stays readable after the site changes.
- `POST /saved {url}` saves any web page, from a share sheet or a pasted
  link. If Sluice already has an entry for that address (tracking
  parameters ignored), that entry is saved; otherwise the page is fetched,
  its article extracted, and it is stored in the "Saved pages" channel
  (`kind: saved`, in no Feed unless you add it to one). Saving
  the same page twice returns the same entry. 400 for an invalid address,
  502 when the page can't be fetched.

### Curation

| Method and path | Body / query | Result |
|---|---|---|
| `GET /entries?filtered=true` | | the Filtered bin: entries hidden by rules |
| `POST /entries/{id}/rescue` | | takes it out of the bin, as unread |
| `POST /entries/{id}/fetch-content` | | fetches the full article now and stores it; 422 if the page has less than the feed, 502 if the page can't be fetched |
| `GET /rules` / `POST /rules` | see below | `{rules}` / 201 rule |
| `PATCH /rules/{id}`, `DELETE /rules/{id}` | any rule fields | rule / 204 |
| `POST /rules/test` | rule fields, `days?` | `{count, entries}`: recent entries it would match (`{id, channel_id, title, is_social, published_at}`; a social post's title is the start of its text), without saving |
| `POST /rules/{id}/run` | `{days?}` (default 30) | `{matched}`: applies a saved rule to stored entries |
| `GET /retention`, `PUT /retention` | retention fields | `{policy, effective}` for your defaults |
| `GET`/`PUT /channels/{id}/retention` | retention fields | `{policy, effective}` for one channel |
| `GET /catalog` | `topic?`, `q?` | `{version, updated, topics, feeds}`; each catalog feed has `subscribed` (you have it as a channel). Subscribe with `POST /channels {url: feed_url}` |
| `GET /catalog/suggestions` | `limit?` (20) | `{suggestions}`: catalog feeds ranked by overlap with what you follow and star, with `score` and `because` (shared tags) |

**Rules** have `name`, `enabled`, an optional scope (`channel_id`, or
`feed_id` for every channel in that Feed; neither means every channel),
`field` (title, author, url,
content, any), `match_type` (`contains`: any text, even inside a word;
`words`: whole words or a phrase, the last word may be plural, so "deal"
matches "Deals" but not "ideal"; `regex`; all ignore case),
`pattern`, `action` and `position` (lower runs first). Actions:

| Action | Effect on a new entry |
|---|---|
| `mute` | hidden in the Filtered bin with the rule's name as the reason; nothing is deleted |
| `mark_read` | arrives read |
| `star` | arrives starred |
| `boost` / `demote` | score ±10 |
| `full_text` | fetch the full article |
| `skip_ai` | AI triage (phase 5) leaves it alone |

**Retention** fields: `keep_read_days`, `expire_unread_days`, `keep_last`
(per channel), `stale_after_days` (when subscribing, entries published longer
ago arrive read). Retention is set per channel and as your defaults (Feeds
have none, since a channel can be in several). `null` inherits (channel,
then your defaults, then built-in: 60, 180, never, 14); `0` means never. Starred and saved
entries are never removed. A removed entry keeps a stub (address and title) so it is
never delivered again; its body is cleared.

**Dedup** is automatic: the same story from a second channel (same address
once tracking parameters are stripped, or the same title within three days)
is stored hidden and listed in the original's `also_in`.

### AI (bring your own LLM)

Sluice calls any OpenAI-compatible chat completions endpoint (a hosted
provider, llama.cpp, llama-swap, Ollama, LM Studio...). Nothing runs until
an endpoint is set, either server-wide (`SLUICE_AI_BASE_URL`,
`SLUICE_AI_MODEL`, `SLUICE_AI_API_KEY`) or per user below. If the endpoint
is down, entries stay visible and are retried later. The server default and
admins' own endpoints may be private addresses; a regular user's own
endpoint may not (see [Private addresses are never
fetched](#private-addresses-are-never-fetched)), and `POST /ai/test` says
so in `problem`.

| Method and path | Body / query | Result |
|---|---|---|
| `GET /ai/settings` | | `{settings, effective, server_default, calls_today}`; the API key is never returned, only `api_key_set` |
| `PUT /ai/settings` | any of `base_url`, `api_key`, `triage_model`, `summary_model`, `digest_model` (`null` clears, falling back to the server default), `triage_mode` (off, flag, hide), `hide_confidence` (0–1, default 0.8), `auto_summary_words` (0 = off), `daily_call_limit` (default 2000, 0 = none), `thinking` (auto, off, on; see below) | as GET |
| `POST /ai/test` | | `{ok, model, milliseconds, verdict, reply, problem}`: runs a sample triage and says whether the reply is usable |
| `GET /ai/usage` | `days?` (30) | `{days: [{day, calls, prompt_tokens, completion_tokens}]}` |
| `POST /entries/{id}/summary` | | entry with `summary`; waits for the model |
| `POST /entries/{id}/feedback` | `{verdict}` (keep, ad, low_value) | entry; your verdict overrides the AI's and becomes an example for that channel |
| `PATCH /channels/{id} {digest}` | digest settings (see [Digests](#digests)) | channel |
| `POST /channels/{id}/digest/run` | | 202 `{started, pending, channel}`: makes a digest (or a briefing) now, in the background |
| `GET /feeds/{id}/catchup` | | 200 the Feed's current catch-up entry, or 204 (see [What I missed](#what-i-missed-catchup)) |
| `POST /feeds/{id}/catchup` | | 202 `{started}`: writes a catch-up for the Feed now |
| `POST /entries/{id}/mark-covered-read` | | `{changed}`: marks the posts a digest, briefing or catch-up covers as read |
| `GET /digests` ... (deprecated) | | see [Deprecated `/digests` routes](#deprecated-digests-routes) |

Models: a job without its own model uses the first model set among triage,
summary and digest, then `SLUICE_AI_MODEL`.

**Thinking.** Models that think before answering (Qwen3, DeepSeek R1 and
the like) are many times slower and can spend a reply's whole token budget
thinking, so Sluice turns thinking off unless `thinking` is `on`:

- `auto` (default) and `off` send `"chat_template_kwargs":
  {"enable_thinking": false}`, which llama.cpp, vLLM and SGLang pass to
  Qwen3-style chat templates. `auto` leaves it out for hosted APIs that
  reject unknown fields (api.openai.com, Azure OpenAI, Anthropic, Google,
  Mistral, Groq, Cohere, DeepSeek); `off` always sends it.
- A server that answers 400 naming the field is asked again without it.
- A server that thinks anyway (a proxy such as llama-swap may strip or
  override the field) is asked again with the reply started by an empty
  `<think></think>` block, which skips the thinking on servers that
  continue a final assistant message (llama.cpp, vLLM).
- Both are remembered per endpoint and model until the server restarts, so
  the extra request happens once. It counts as one call.
- `on` sends nothing and allows 4096 more tokens per reply for the thinking.

Replies are read without any `<think>…</think>` block and without
`reasoning_content`/`reasoning`; a reply that is only thinking fails with
"the model spent its whole answer thinking", which `POST /ai/test` reports.
`effective.thinking` in `GET /ai/settings` says what calls do: `off`, `on`,
or `default` (a hosted API under `auto`: the model decides).

**Triage** classifies new entries as `keep`, `ad` (the post exists to sell:
sponsored posts, deal roundups, affiliate lists) or `low_value` (clickbait,
filler). Obvious sponsorship labels are caught without a model, verdicts
are cached by content, and entries go in batches. Modes, set for all
channels in settings and per channel with `PATCH /channels/{id}
{ai_triage}` (`null` follows settings):

- `off`: not classified.
- `flag`: the verdict is shown (entries carry `ai: {verdict, confidence, reason}`), nothing is hidden.
- `hide`: ads and low-value entries at or above `hide_confidence` go to the
  Filtered bin with a reason such as `AI: Ad (deal roundup)`. Entries you
  already read, starred or saved are never hidden.

A membership can also set `ai_triage` for the channel within one Feed. A
channel that is off by its own setting is still classified when some Feed
asks for `flag` or `hide` there; the verdict is recorded (and shown, as with
`flag`) but nothing is hidden globally: a Feed whose membership says `hide`
leaves those entries out of its composed stream
(`GET /feeds/{id}/stream`) only.

Turning triage on applies to entries arriving from then on (at most 48
hours back). Rescuing an entry the AI hid records it as "keep" for that
channel; recent corrections are shown to the model as examples.

**Summaries**: on demand, or automatically for new entries longer than
`auto_summary_words`. Entries carry `summary`.

### Digests

A channel can be read **in digest mode**: instead of each post, the channel
sends a summary of its posts every so often, as one post of its own. Off by
default. A digest is an ordinary entry of the channel (same `channel_id`),
so in a Feed it is one post of that channel and the channel's weight applies
to it as to any post.

`PATCH /channels/{id} {"digest": {...}}` turns it on, changes it or turns it
off (`{"digest": {"enabled": false}}`, or `"digest": null`). Given keys are
merged into the current settings. Only regular channels (`kind: regular`)
have digest mode (400 otherwise).

```json
"digest": {
  "enabled": true,
  "schedule": {"type": "daily", "hour": 7, "utc_offset_minutes": -360},
  "max_posts_per_digest": 40,
  "covers_from": "2026-12-21T13:00:00.000Z",
  "next_run_at": "2026-12-23T13:00:00.000Z", "last_run_at": null,
  "last_error": null, "last_entry_id": null,
  "pending": 12, "running": false, "fallback": false
}
```

- `schedule` is one of `{"type": "daily", "hour": 0–23, "utc_offset_minutes"}`
  (once a day at that local hour), `{"type": "every_hours", "hours": 1–168}`
  or `{"type": "every_posts", "count": 2–200}` (as soon as that many posts
  are waiting). Every type takes `utc_offset_minutes` (±840, default 0),
  used for the digest's title ("Tuesday evening digest"). Default
  `{"type": "daily", "hour": 7}`.
- `max_posts_per_digest` (5–100, default 40): a digest covers at most this
  many posts; more waiting posts make several digests ("part 1 of 3"),
  never a shorter one that leaves posts out.
- The rest is read-only: `covers_from` (posts first seen from then on go
  into digests: 24 hours before digest mode was turned on, so the first
  digest catches up on the last day; older posts stay as they were),
  `pending` (posts waiting for the next digest), `running`, `next_run_at`
  (`null` for `every_posts`), `last_run_at`, `last_entry_id` (the newest
  digest) and `last_error`.
- **`fallback`**: true when the last attempt failed (no AI endpoint, the
  daily call limit, the endpoint down...). `last_error` says why. Waiting
  posts are then shown one by one, as without digest mode, so nothing is
  lost; Sluice tries again within the hour (or at the next schedule point)
  and once it succeeds they are folded into a digest.
- `channel.digest` is `null` for a channel that never had digest mode.

While digest mode is on (and not in `fallback`), the channel's posts first
seen since `covers_from` are **not in composed Feed streams**
(`GET /feeds/{id}/stream`, Feed previews): its digests are. In `fallback`,
only posts already in a digest are left out. Posts stay stored, searchable
and listed by `GET /entries` (the channel's own page). Clients that build
their own lists (Tailrace's Today) apply the same rule:

> hide an entry when its channel's `digest.enabled`, the entry has no
> `digest`, it was first seen (`created_at`) at or after `covers_from`, and
> either `in_digest` is set or the channel is not in `fallback`.

`POST /channels/{id}/digest/run` makes a digest of the waiting posts now
(202 `{"started": true, "pending": 12, "channel": {...}}`; `started` is
false when nothing is waiting or one is already being written; 409 when no
AI endpoint is configured). The schedule goes on as before.

**Entries.** A digest entry carries `digest`; a post a digest covers
carries `in_digest` (the digest entry's id, else `null`):

```json
{
  "id": 9120, "channel_id": 12, "title": "Hacker News — Tuesday digest (23 posts)",
  "url": "", "content": "<p>Overview…</p><h3>…</h3>…",
  "digest": {
    "kind": "channel",
    "covered_ids": [9001, 9002],
    "generated_at": "2026-12-22T13:00:04.000Z",
    "model": "qwen3-14b",
    "feed_id": null,
    "overview": "Two or three sentences…",
    "sections": [
      {"title": "Databases", "summary": null, "items": [
        {"entry_id": 9001, "channel_id": 12, "channel_title": "Hacker News",
         "title": "Postgres 19 released", "url": "https://…",
         "summary": "Postgres 19 adds …", "rank": null}
      ]}
    ],
    "calls": 6, "prompt_tokens": 18000, "completion_tokens": 2400
  },
  "in_digest": null
}
```

`kind` is `channel` (a channel's digest), `briefing` or `catchup` (below).
`sections` are in reading order; every covered post is in exactly one
section's `items`, with its own `entry_id` so a client can open it.
`summary` of an item is that post's own summary (`null` for the
lower-ranked posts a briefing only lists). `content` is the same as
sanitised HTML for clients that only show HTML (Miniflux, Google Reader):
the overview, a heading per topic with each post's summary and link, and a
"Covered posts" list at the end. Every link is the post's own address,
put there by Sluice, never by the model.

**Read state.** Covered posts don't count in unread counts
(`unread_count` of channels and Feeds). Marking a channel's digest read
(any API) marks the posts it covers read too.
`POST /entries/{id}/mark-covered-read` marks the covered posts of any
digest, briefing or catch-up read: `{"changed": 23}`.

**How a digest is written** (map, then reduce):

1. *Map*: each post is summarised on its own, from its full text when
   Sluice has it (the post's existing `summary` is reused). The model is
   told to keep the concrete facts (names, numbers, dates, versions,
   prices, places, short quotes), not to speculate, and to say "unclear"
   rather than invent. Short posts go several to a call; a post whose
   summary can't be had is represented by the start of its own text.
2. *Reduce*: the model groups the posts into topics and writes a 2–4
   sentence overview; Sluice then builds each topic section from the posts'
   own summaries. A post the model's answer leaves out (or a reply that
   isn't usable at all) is put in an "Other posts" section with its
   summary: **a post is never dropped.** Large batches are reduced in
   chunks within a per-call budget, and the topics merged.

Every call counts against `daily_call_limit` and is recorded in
`GET /ai/usage`; the digest's own `calls` and token counts are in its
`digest` field. Titles read "{channel} — Tuesday digest (23 posts)" (daily),
"{channel} — Tuesday evening digest (10 posts)" (other schedules), with
", part 2 of 3" when split.

### AI channels

Two channel types are written by Sluice instead of fetched. They are
channels (`kind: digest`, never fetched, `brand: web`), so they can be put
in any Feed with a weight like any channel. Create them with
`POST /channels {"spec": {"kind": "briefing", "config": {...}}, "feed_ids"?, "weight"?, "title"?}`
(`{"spec": {"config": {"kind": "briefing", "config": {...}}}}` works too)
and change them with `PATCH /channels/{id} {config}` (merged, validated;
400 for bad values). They have no `url` to fetch: `url` is
`sluice:briefing/all`, `sluice:briefing/feed/{id}` or `sluice:catchup`.

#### Morning briefing (`briefing`)

One post a day at a set hour summarising what came in since the previous
briefing (the last 24 hours for the first one), across one Feed or all your
channels. Config:

```json
{"feed_id": 5, "hour": 7, "utc_offset_minutes": -360, "max_posts": 60}
```

`feed_id` `null` means all regular channels. `max_posts` (10–150, default
60) posts get a summary; the rest are still listed (title and link, in an
"Also in this period" section). Posts are ranked by how many channels
carried the story (duplicates found by dedup), then rule score and the
source's engagement; the top five form "Top stories", the others are
grouped by topic as in a digest. Covered posts are not marked or hidden:
a briefing is an overview, the posts stay in their channels. Its `digest`
field has `kind: "briefing"`, items carry `rank` (1 = top story), and
`channel.digest` shows its schedule state (`next_run_at`, `last_error`...;
read-only: change the hour through `config`). Default title "Morning
briefing" (or "Morning briefing: {Feed}"); 409 if you already have a
briefing for that Feed (or for all channels).
`POST /channels/{id}/digest/run` writes one now.

#### What I missed (`catchup`)

A catch-up written when you come back to a Feed after a while with a lot
unread. One "What I missed" channel serves every Feed (409 for a second
one). Config:

```json
{"away_hours": 36, "min_unread": 30, "max_posts": 80}
```

You count as away from a Feed when nothing in it was marked read for
`away_hours` (1–720, default 36) and at least `min_unread` (5–1000,
default 30) of its posts are unread. Posts already in a channel digest are
represented by that digest.

- **`GET /feeds/{id}/catchup`**: 200 with the Feed's current catch-up (an
  unread catch-up entry for that Feed written in the last `away_hours`), or
  204 with a `Sluice-Catchup` header saying why there is none:
  `generating` (being written now; ask again in a little while: a call
  that finds you away starts it), `not-needed`, `not-configured` (no "What
  I missed" channel) or `no-ai`. Tailrace shows the entry at the top of
  the Feed.
- **`POST /feeds/{id}/catchup`**: writes one now whatever the away rule
  says (202 `{"started": bool}`; 409 without a "What I missed" channel or
  AI endpoint).

The entry's `digest` has `kind: "catchup"` and `feed_id`; it is ranked
like a briefing. `covered_ids` are the unread posts it covers:
`POST /entries/{id}/mark-covered-read` ("Mark all covered as read").

### Deprecated `/digests` routes

Digest jobs (`/digests`, scopes `all`, `feed`, `channel`, `hackernews`)
are replaced by digest mode and briefing channels. The routes still work in
this version and will be removed in the next:

| Method and path | Now |
|---|---|
| `GET /digests`, `GET /digests/{id}` | the old jobs as before, each with `deprecated: true` and `migrated_to: {"type": "channel_digest" or "briefing", "channel_id"}`; schedule fields (`next_run_at`, `last_run_at`, `last_error`, `last_entry_id`, `running`, `enabled`) are those of the channel it became |
| `POST /digests` | creates the equivalent (below) and answers 201 in the old shape |
| `PATCH /digests/{id}` | `enabled`, `hour`, `utc_offset_minutes`, `every_days` and `max_items` change the equivalent; other fields are ignored |
| `DELETE /digests/{id}` | 204; turns the channel's digest mode off, or disables the briefing channel (its posts stay) |
| `POST /digests/{id}/run` | runs the equivalent: 202 `{started, digest}` |

**Migration of existing digests** (on the first start of this version, and
for every `POST /digests` since):

- `channel` scope: digest mode on that channel, with schedule `daily` at the
  job's hour and offset (`every_hours: 24 × every_days` when it ran less
  often than daily), `max_posts_per_digest` = `max_items` (5–100), enabled
  as the job was. A channel that already had digest settings keeps them.
- `hackernews` scope: digest mode, as above, on your Hacker News channel
  (the first `hackernews` channel, else a feed from `news.ycombinator.com`
  or `hnrss.org`); without one, a briefing channel for all channels.
- `all` and `feed` scopes: a briefing channel for all channels or for that
  Feed, titled with the job's name, at the job's hour; a briefing that
  already exists for the same scope is reused.
- Digests written before stay where they are: entries of the "Digests"
  pseudo-channel (`kind: digest`, `channel_type: rss`, url
  `sluice:digests`), unread or read as they were, readable through
  `GET /entries?channel_id=` and sync. Nothing new is written there.
  Tailrace no longer lists it in its navigation; it is still under
  Channels.

### Discover

Discover is a daily "newspaper" of posts from sources you **don't**
follow. It tests what you find interesting, learns it from your reactions
and reading, and recommends channels to follow. Everything is local and
explainable; no AI is needed.

**The candidate pool.** Sluice keeps a pool of sources shared by every
user of the server: the curated catalog compiled into the binary
(`server/catalog/discover.json`, about 270 sources across 42 interests:
blogs and magazines, YouTube channels, podcasts, Lemmy communities,
Mastodon accounts, Bluesky feeds, Hacker News, Wikipedia's daily picks and
APOD; checked with `server/catalog/check_discover.py`), plus **linked
sources** found through each user's own channels (below). Their posts
are stored apart from entries (migration 0024): they never touch unread
counts, sync, or the Miniflux and Google Reader APIs. The pool is only
polled while someone uses Discover (an edition in the last 14 days): one
source at a time, up to 6 every 5 minutes, each source about every 8–11
hours, backing off on errors and retired after 8 failures in a row. When
the pool is thin (under 40 sources checked) opening Discover warms it up:
about 45 sources, a few from every interest, 3 at a time. Posts are kept
28 days (longer while an edition shows them). `SLUICE_DISCOVER_POLL=off`
turns all of Discover's network use off.

**Linked sources (organic discovery).** Once a day, for each user of
Discover, Sluice counts the sites (and YouTube channels) their channels'
posts of the last 30 days link to, leaving out the channels' own sites,
sites they already follow, and platforms (social networks, shorteners,
shops, Wikipedia...). Sites linked at least twice are probed for a feed
(at most 4 a day, each site once a month) and join that user's pool with
the interest `linked`; one followed site a day is also checked for a
blogroll (`<link rel="blogroll">` OPML, or a `/blogroll` page's feed
links). Their suggestions say "Linked 3 times from Kottke".

**The interest model.** Every reaction is a signal with the features of
its post: its source's interests (`t:space`), its keywords (`k:saturn`;
title and text words and names, by the tokeniser World News clusters
with, TF-IDF weighted), the source (`s:<key>`) and its type
(`y:podcast`). Each feature collects decayed evidence for and against
(half-life 45 days for explicit reactions, 21 for implicit ones; nothing
older than 240 days), and its preference is `(for − against) / (for +
against + 2)`. Signal values: `more` (👍) +3, `less` (👎) −3, `save` +2,
`follow` +4, `hide` −4 (source and type only), `open` +0.5, `skip`
(scrolled past quickly) −0.25, `dwell` (reading time): under 5 s −0.4,
else 0.3 + 1.7 × min(1, seconds / expected), where expected is the
post's words at 240 a minute, between 20 s and 5 min. Starred and saved
entries of your own Feeds count too, at half weight (their keywords, and
the interests of channels that are catalog sources). Your edits win:
a muted feature is −1 and never shown, a boosted one at least +0.5.

**Editions.** An edition has up to 24 stories. Each is either *exploit*
(the best prediction) or *explore* (a test): interests are arms of a
Thompson sampler (Beta(1 + for, 1 + against)); every edition draws once
per arm and tests the best draws among interests still uncertain, plus
one untested source type. The share of tests starts at 90% and falls
with explicit reactions to a floor of 25%. Diversity: at most 2 stories
per source, 4 per interest, and 40% per source type. A new edition is
made when the last is 18 hours old (or on demand). Stories of your last
4 editions and posts you reacted to don't come back.

**Routes** (native API, signed in):

| Method and path | Body / query | Result |
|---|---|---|
| `GET /discover/edition` | | the current edition (made when there is none, the last is 18 h old, or it was thin while the pool warmed up) |
| `POST /discover/editions` | | 201 a new edition now (200 with `edition: null` while the pool is empty) |
| `GET /discover/editions` | | `{editions: [{id, number, created_at, explore_share}]}`, newest first |
| `GET /discover/editions/{id}` | | that edition |
| `GET /discover/posts/{id}` | | `{post, source, reaction, saved}`; `post.content` is the extracted article once fetched |
| `POST /discover/posts/{id}/article` | | fetches the article behind the post (Readability), kept: `{post}`; 422 when the page has no readable article |
| `POST /discover/signals` | `{signals: [{post_id or entry_id, kind, seconds?, undo?, at?}]}` (≤ 200) | `{accepted, follow_prompt}` |
| `GET /discover/interests` | | your profile (below) |
| `PUT /discover/interests` | `{feature, action: "mute" \| "boost" \| null}` | 204. `feature` is `t:<interest>`, `k:<keyword>` or `y:<type>` |
| `GET /discover/suggestions` | `limit?` (≤ 100, default 20) | `{suggestions: [{source, score, reasons, recent}]}` |
| `GET /discover/sources` | `state?` (`followed`, `hidden`, `dismissed`), `interest?` | `{sources}` |
| `GET /discover/sources/{id}` | | `{source, posts}` |
| `POST /discover/sources/{id}/follow` | `{feed_ids?, weight?}` (optional) | 201 `{channel, source}` (200 when you already had it). The source leaves the pool |
| `POST`/`DELETE /discover/sources/{id}/hide` | | 204: hidden (none of its posts again) / shown again. 409 for a followed source |
| `POST /discover/sources/{id}/dismiss` | | 204: no follow prompt for it (it stays in the pool) |
| `DELETE /discover/profile` | | 204: forgets reactions, edits, editions, hidden sources and dismissed prompts (followed sources stay) |
| `GET /feeds/{id}/adaptive` / `PUT /feeds/{id}/adaptive` | `{enabled}` to set | adaptive proportions (below) |

An edition:

```json
{
  "edition": {"id": 7, "number": 7, "created_at": "...", "explore_share": 0.42},
  "items": [{
    "position": 0, "mode": "exploit",
    "reason": {"kind": "interest", "interest": "space", "example": "Saturn’s rings are young", "text": "Because you liked “Saturn’s rings are young”"},
    "reaction": null, "opened": false, "saved": false,
    "post": {"id": 812, "channel_id": -31, "source_id": 31, "title": "...", "url": "...", "content": "...", "image": "...", "status": "unread", "...": "entry fields"},
    "source": {"id": 31, "key": "planetary-society", "title": "The Planetary Society", "kind": "rss", "brand": "rss",
               "site_url": "...", "icon_url": null, "interests": [{"id": "space", "title": "Space"}], "origin": "catalog",
               "linked_from": null, "state": null, "channel_id": null, "...": "..."}
  }],
  "follow_prompts": [{"source": {...}, "reasons": [{"kind": "liked", "count": 3, "examples": ["..."], "text": "You liked 3 of its posts"}]}],
  "pool": {"sources": 271, "fetched": 180, "posts": 2400},
  "warming": false
}
```

`post` has the fields of an [entry](#routes) (so entry views can show it)
plus `source_id`, `image` and `words`; its `channel_id` is the source id
negated, never one of your channels, `status` is `read` once you
opened it, and an untitled (social) post's `title` is the start of its
text. The lead story is never a social post. `reason.kind` is `source` ("You liked 3 posts from X"),
`interest`, `keyword`, `kind` (a source type you like), `explore`
("Trying something new: Space"), `retest` ("Checking again: Golf") or
`explore_kind` ("Trying something new: podcasts"); `text` is the
sentence to show. `warming` is true while the pool is still being filled;
poll `GET /discover/edition` again in a minute. `follow_prompts` are
sources whose posts you liked at least twice (clearly more likes than
dislikes), at most 3, not followed, hidden or dismissed.

**Signals.** `kind` is `more`, `less`, `open`, `dwell` (with `seconds`),
`skip`, `save` or, for your own entries (`entry_id`), also `star`. A
thumb replaces the opposite thumb on the same post; `undo: true` takes a
thumb or save back. `save` also puts the page on your reading list
(`POST /saved`). `at` (RFC 3339, within the last week) dates signals
queued offline. Clients batch implicit signals: Tailrace sends a `dwell`
when a story is left after 5 s or more, and `skip` for stories that were
on screen briefly and scrolled past. `follow_prompt` in the answer is the
prompt a like just earned, if any. `follow` and `hide` use their routes.

**Interests.** `GET /discover/interests`:

```json
{
  "summary": "You seem into Space, Woodworking and Motorsport.",
  "liked": [{"feature": "t:space", "kind": "interest", "id": "space", "label": "Space",
             "affinity": 0.71, "confidence": 9.3, "edit": null, "liked": ["Saturn’s rings are young"]}],
  "disliked": [...], "muted": [...],
  "available": [{"id": "space", "title": "Space", "group": "Science"}],
  "stats": {"signals": 84, "explicit": 22, "explore_share": 0.43}
}
```

`kind` is `interest`, `keyword` or `type`; `affinity` is the preference
times how sure the model is (−1 to 1); `liked` names the posts that
taught it. `available` lists every interest, to boost one before
Discover has tried it.

**Suggestions.** Every pool source you neither follow nor hid, scored by
what the model knows about it (0.5 × the source, 0.35 × its interests,
0.1 × its type) plus a bonus for linked sources; `reasons` are
`liked`, `interest`, `kind` and `linked`, each with `text`. `recent` is
its three newest posts.

**Adaptive proportions.** An opt-in nudge of a Feed's channel weights
toward the channels whose posts you engage with (off for every Feed
until turned on). Engagement is the signals on your own entries (`star`,
`dwell`, `open`, `skip`), decayed with a 21-day half-life; per channel
`factor = 1 + 0.4 × pref`, rounded to 0.1 so cursors stay valid, and
1 with too little evidence. The composed stream multiplies each
membership's `weight` by it; the weights you set are never changed, so
turning it off restores them. `GET /feeds/{id}/adaptive` →
`{enabled, max_nudge, channels: [{channel_id, weight, factor,
effective_weight, engagement: {for, against}}]}`.

### OPML

`GET /api/v1/opml` exports your channels: each Feed is a folder (a channel
in two Feeds appears in both) and channels in no Feed are at the top
level. Only `rss` channels are exported (other types have no OPML form).

`POST /api/v1/opml` imports the OPML document sent as the raw body (any
content type). Every outline with an `xmlUrl` becomes a channel, without
fetching it (the scheduler checks new channels right away); its folder is
a Feed, found by title (ignoring case) or created, which the channel joins.
A channel you already have joins the folder's Feed too. Answer (200):

```json
{"created": 12, "already_subscribed": 3, "invalid": ["ftp://example.com/feed.xml"]}
```

- `created` (number): outlines that became new channels.
- `already_subscribed` (number): outlines whose address you already had,
  including an address repeated in the document (e.g. in two folders).
- `invalid` (**array of strings**, possibly empty): the `xmlUrl` of each
  outline skipped because it isn't an http(s) address, as written in the
  document, in document order. An address without a scheme is read as
  `https://`.

400 if the body isn't UTF-8 or isn't OPML. The Miniflux route
(`POST /v1/import`) imports the same way and answers 201 `{"message":
"Feeds imported successfully", "created", "existing", "skipped"}` with
`existing` = `already_subscribed` and `skipped` = `[{"feed_url": "...",
"error": "invalid URL"}]` for each entry of `invalid` (Miniflux itself
answers only `message`).

### Delta sync

`GET /api/v1/sync?since=<cursor>` returns everything that changed after the
cursor:

```json
{
  "reset": false,
  "cursor": 1234,
  "has_more": false,
  "channels": [...],
  "feeds": [...],
  "memberships": [{"feed_id": 5, "channel_id": 12, "weight": 1.0, "ai_triage": null, "position": 0}],
  "entries": [...],
  "deleted": {
    "channels": [],
    "feeds": [],
    "memberships": [[5, 12]],
    "entries": []
  }
}
```

Store `cursor` and pass it next time; repeat while `has_more` is true.
Upserts carry the full current object; deletions carry ids, and membership
deletions carry `[feed_id, channel_id]` pairs. A membership change also
sends its channel (for `feed_ids`) and Feed (for `channel_count`) again.
Deleting a channel or a Feed deletes its memberships, which are reported
too. Entries that
leave view (read and pruned by retention, filtered, duplicates, removed) come
as deletions too. Deletions are kept for 30 days: if a cursor is older than
that, the answer is just `{"reset": true}` and the client should drop its
local copy and sync again from 0. The upgrade that introduced channels and
Feeds (migration 0008) does this to every existing cursor, since the shapes
changed.

## Compatibility notes

What differs from Miniflux and FreshRSS:

- Miniflux's "save" button (`POST /v1/entries/{id}/save`) puts the entry
  on Sluice's reading list instead of sending it to a third-party service.
  Google Reader clients can't see the reading list.
- Feed icons: Miniflux's `GET /v1/feeds/{id}/icon` and `GET /v1/icons/{id}`
  answer `{id, mime_type, data}` with `data` as `<mime type>;base64,<bytes>`,
  and feeds carry `icon: {feed_id, icon_id}` (`icon_id` 0 without an icon),
  as in Miniflux. Google Reader subscriptions carry `iconUrl`, an absolute
  link to the native icon route, only when `SLUICE_BASE_URL` is set (empty
  otherwise).
- Miniflux's `crawler` and `scraper_rules` feed settings map to Sluice's
  full text and CSS selector. `fetch-content` always stores the article it
  fetches (Miniflux only does with `update_content=true`), and returns the
  stored content when the page has nothing better.
- Filtered entries and duplicates are hidden from Miniflux and Google
  Reader clients (they look removed); the Filtered bin is in the native API.
- **Miniflux**: Miniflux feeds are Sluice channels and categories are
  Sluice Feeds. A Miniflux feed has exactly one category, so each channel
  has a *home* Feed: the first Feed it joined, re-picked from its remaining
  Feeds (in Feed order) when it leaves that one. A channel's category is
  its home Feed, or your first Feed when it is in none (the pseudo-channels
  "Saved pages" and "Digests" included), so every feed has a real
  category. Category listings, entries, counts and mark-as-read cover the
  channels whose category that is; a channel's other Feeds are invisible
  to Miniflux clients.
  - Creating a feed with `category_id` adds it to that Feed; without one it
    goes into your first Feed, as Miniflux always assigns a category.
  - Changing a feed's `category_id` moves its home membership (it leaves
    the old category's Feed and joins the new one); memberships in other
    Feeds, with their settings, stay.
  - Deleting a category deletes only the Feed and keeps its feeds (they
    move to another of their Feeds, or show under your first category);
    Miniflux itself deletes them. Your last category can't be deleted
    (409).
- **Google Reader**: subscriptions are channels and labels (folders) are
  Feeds; a channel in several Feeds has several labels. `subscription/edit`
  with `a=user/-/label/X` adds the channel to Feed X (created if needed)
  and `r=` takes it out of that Feed only; subscribing with a label adds it
  to that Feed. `rename-tag` renames the Feed and `disable-tag` deletes it
  (its channels stay; 409 for your last Feed). Label streams, unread counts
  and mark-all-as-read cover every channel in the Feed. `feed/<url or id>`
  streams are channels.
- Sluice doesn't support per-item labels: Google Reader `edit-tag` with a
  label is accepted and ignored. Read, kept-unread and starred work.
- The Google Reader write token (`T`) is issued but not checked; requests
  are authenticated by the `Authorization` header, as in Miniflux.
- Sorting a Miniflux entry list by `status`, `title`, `author`,
  `category_id` or `category_title` falls back to publication time.
