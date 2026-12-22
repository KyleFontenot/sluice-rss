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

| Method and path | Body / query | Result |
|---|---|---|
| `POST /auth/login` | `{username, password, device_name?}` | 201 `{token, user}` |
| `POST /auth/logout` | | 204, revokes the token used |
| `GET /me` | | user |
| `POST /me/password` | `{current_password, new_password}` (8 to 1024 characters) | `{signed_out_devices}`: every other device is signed out; 403 if the current password is wrong |
| `GET /tokens` / `POST /tokens` / `DELETE /tokens/{id}` | `{name}` to create | list (`current` marks yours) / 201 `{id, token}` / 204 |
| `GET /categories` | | `{categories: [{id, title, feed_count, unread_count}]}` |
| `POST /categories`, `PATCH /categories/{id}`, `DELETE /categories/{id}` | `{title}` | deleting moves its feeds to "Uncategorized" |
| `GET /feeds`, `GET /feeds/{id}` | | feeds with `unread_count`, `last_error` |
| `POST /feeds` | `{url, category_id?, title?}` | 201 feed. `url` may be a web page; Sluice finds its feed. 409 if already subscribed |
| `PATCH /feeds/{id}` | `{title?, feed_url?, site_url?, category_id?, disabled?}` | feed |
| `DELETE /feeds/{id}` | | 204 |
| `POST /feeds/{id}/refresh` | | checks now: `{result: updated|not_modified|failed, ...}`; a feed without an icon also gets another look for one |
| `POST /feeds/refresh` | | 202, queues every feed |
| `POST /discover` | `{url}` | `{feeds: [{url, title, type}]}` |
| `GET /entries` | `status` (comma list of unread, read, removed), `starred`, `saved`, `feed_id`, `category_id`, `q` (full-text), `before_id`, `after_id`, `order` (published, created, changed, id, saved), `direction` (desc, asc), `limit` (≤1000), `offset` | `{total, entries}`, newest first by default |
| `GET /entries/{id}` | | entry |
| `POST /entries/state` | `{ids, status?, starred?, saved?}` | `{changed}`; for replaying offline changes, ≤5000 ids |
| `POST /saved` | `{url}` | 201 entry: saves any web page for later (see below) |
| `POST /entries/mark-read` | `{feed_id? or category_id?, before?}` | `{changed}`; `before` limits to entries first seen by then |
| `GET /sync` | `since` (cursor, 0 at first), `limit` (≤5000) | see below |
| `GET /opml` / `POST /opml` | OPML body to import | OPML / `{created, already_subscribed, invalid}` |
| `GET /icons/{id}` | | the icon's bytes with its `Content-Type`; **no auth needed** (see below) |

Entries also carry `filtered_reason` (why it's in the Filtered bin), `score`
(raised by boost rules, lowered by demote rules), `full_text` (whether
`content` is the extracted article) and `also_in` (other feeds that carried
the same story) and `saved_at`. Feeds carry `full_text` and
`scraper_selector`, settable with `PATCH /feeds/{id}`, and `kind`: `feed`,
or `saved` for the feed that holds pages saved by URL (never fetched; a
client may show it as part of the reading list instead of as a feed).

### Feed icons

Feeds carry `icon_id` (a number, or null when Sluice has no icon for the
feed), in `GET /feeds` and in the feed objects of `GET /sync`; a new icon
counts as a feed change for sync. Load the image from
`GET /api/v1/icons/{icon_id}`.

Sluice looks for a feed's icon after its first successful fetch and again
every 30 days: the feed's own icon or logo element, else the best
`<link rel="icon" | "shortcut icon" | "apple-touch-icon">` on the site's home
page (largest `sizes` first), else the site's `/favicon.ico`. Icons are PNG,
JPEG, GIF, ICO, WebP or SVG, at most 256 KiB, and stored once per distinct
image. Looking for one never affects the feed's refresh or its errors.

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
  its article extracted, and it is stored in the "Saved pages" feed. Saving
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
| `POST /rules/test` | rule fields, `days?` | `{count, entries}`: recent entries it would match, without saving |
| `POST /rules/{id}/run` | `{days?}` (default 30) | `{matched}`: applies a saved rule to stored entries |
| `GET /retention`, `PUT /retention` | retention fields | `{policy, effective}` for your defaults |
| `GET`/`PUT /categories/{id}/retention`, `GET`/`PUT /feeds/{id}/retention` | retention fields | `{policy, effective}` |
| `GET /catalog` | `topic?`, `q?` | `{version, updated, topics, feeds}`; each feed has `subscribed`. Subscribe with `POST /feeds {url: feed_url}` |
| `GET /catalog/suggestions` | `limit?` (20) | `{suggestions}`: catalog feeds ranked by overlap with what you follow and star, with `score` and `because` (shared tags) |

**Rules** have `name`, `enabled`, an optional scope (`feed_id` or
`category_id`; neither means every feed), `field` (title, author, url,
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
(per feed), `stale_after_days` (when subscribing, entries published longer
ago arrive read). `null` inherits (feed, then category, then your defaults,
then built-in: 60, 180, never, 14); `0` means never. Starred and saved
entries are never removed. A removed entry keeps a stub (address and title) so it is
never delivered again; its body is cleared.

**Dedup** is automatic: the same story from a second feed (same address
once tracking parameters are stripped, or the same title within three days)
is stored hidden and listed in the original's `also_in`.

### AI (bring your own LLM)

Sluice calls any OpenAI-compatible chat completions endpoint (a hosted
provider, llama.cpp, llama-swap, Ollama, LM Studio...). Nothing runs until
an endpoint is set, either server-wide (`SLUICE_AI_BASE_URL`,
`SLUICE_AI_MODEL`, `SLUICE_AI_API_KEY`) or per user below. If the endpoint
is down, entries stay visible and are retried later.

| Method and path | Body / query | Result |
|---|---|---|
| `GET /ai/settings` | | `{settings, effective, server_default, calls_today}`; the API key is never returned, only `api_key_set` |
| `PUT /ai/settings` | any of `base_url`, `api_key`, `triage_model`, `summary_model`, `digest_model` (`null` clears, falling back to the server default), `triage_mode` (off, flag, hide), `hide_confidence` (0–1, default 0.8), `auto_summary_words` (0 = off), `daily_call_limit` (default 2000, 0 = none) | as GET |
| `POST /ai/test` | | `{ok, model, milliseconds, verdict, reply, problem}`: runs a sample triage and says whether the reply is usable |
| `GET /ai/usage` | `days?` (30) | `{days: [{day, calls, prompt_tokens, completion_tokens}]}` |
| `POST /entries/{id}/summary` | | entry with `summary`; waits for the model |
| `POST /entries/{id}/feedback` | `{verdict}` (keep, ad, low_value) | entry; your verdict overrides the AI's and becomes an example for that feed |
| `GET /digests`, `POST /digests` | digest fields | `{digests}` / 201 digest |
| `GET`/`PATCH`/`DELETE /digests/{id}` | digest fields | digest / 204 |
| `POST /digests/{id}/run` | | 202 `{started, digest}`: generates it now in the background; the result arrives as an entry |

Models: a job without its own model uses the first model set among triage,
summary and digest, then `SLUICE_AI_MODEL`. Use a model or alias with
thinking turned off; `POST /ai/test` reports a model that only thinks.

**Triage** classifies new entries as `keep`, `ad` (the post exists to sell:
sponsored posts, deal roundups, affiliate lists) or `low_value` (clickbait,
filler). Obvious sponsorship labels are caught without a model, verdicts
are cached by content, and entries go in batches. Modes, set for all feeds
in settings and per feed with `PATCH /feeds/{id} {ai_triage}` (`null`
follows settings):

- `off`: not classified.
- `flag`: the verdict is shown (entries carry `ai: {verdict, confidence, reason}`), nothing is hidden.
- `hide`: ads and low-value entries at or above `hide_confidence` go to the
  Filtered bin with a reason such as `AI: Ad (deal roundup)`. Entries you
  already read, starred or saved are never hidden.

Turning triage on applies to entries arriving from then on (at most 48
hours back). Rescuing an entry the AI hid records it as "keep" for that
feed; recent corrections are shown to the model as examples.

**Summaries**: on demand, or automatically for new entries longer than
`auto_summary_words`. Entries carry `summary`.

**Digests** have `name`, `scope` (all, category, feed, hackernews),
`feed_id` or `category_id` for those scopes, `window_hours` (24), `hour`
(local hour to run, 7) with `utc_offset_minutes`, `every_days` (1),
`max_items` (25) and, for Hacker News, `min_points` (100). Responses add
`next_run_at`, `last_run_at`, `last_error`, `last_entry_id` and `running`.
A digest is stored as an unread entry in the "Digests" feed (`kind:
digest`), so Miniflux and Google Reader clients see it too.

- Feed digests group the window's top entries (by score, then newest)
  into themes with an overview. Every link is built by Sluice, not the
  model.
- Hacker News digests take the top stories by points in the window (at
  most 15, from the public HN APIs; no account needed). Each story gets a
  summary of its article and of its discussion, then an overview of the
  whole digest.

### Delta sync

`GET /api/v1/sync?since=<cursor>` returns everything that changed after the
cursor:

```json
{
  "cursor": 1234,
  "has_more": false,
  "categories": [...],
  "feeds": [...],
  "entries": [...],
  "deleted": { "feeds": [], "categories": [], "entries": [] }
}
```

Store `cursor` and pass it next time; repeat while `has_more` is true.
Upserts carry the full current object; deletions carry ids. Entries that
leave view (read and pruned by retention, filtered, duplicates, removed) come
as deletions too. Deletions are kept for 30 days: if a cursor is older than
that, the answer is just `{"reset": true}` and the client should drop its
local copy and sync again from 0.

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
- Deleting a category through the Miniflux API keeps its feeds (moved to
  "Uncategorized"); Miniflux itself deletes them.
- Sluice doesn't support per-item labels: Google Reader `edit-tag` with a
  label is accepted and ignored. Read, kept-unread and starred work.
- The Google Reader write token (`T`) is issued but not checked; requests
  are authenticated by the `Authorization` header, as in Miniflux.
- Sorting a Miniflux entry list by `status`, `title`, `author`,
  `category_id` or `category_title` falls back to publication time.
