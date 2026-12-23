# Sluice + Tailrace — project plan

A self-hosted feed server that decides what is worth reading, and an iOS app that reads it.

Drafted 2026-12-20, decisions settled 2026-12-21.

## Goals

1. **Server (Sluice)**: one container that collects feeds, like Miniflux, but with opinionated curation: rules, AI triage of ads and junk, full-text extraction, summaries and digests, per-feed delivery budgets, and automatic cleanup.
2. **iOS app (Tailrace)**: a native, offline-first reader that uses everything the server can do.
3. **Compatibility**: existing Miniflux and Google Reader clients work against the server unchanged.

Non-goals for v1: multi-tenant hosting, a full web reader, Android, social features.

## Names

**Decided: Sluice (server) and Tailrace (iOS app).** A sluice gate meters and filters flow (a nod to "flux"); the tailrace is the channel that carries the water away downstream of it.

The server's package, repo and image name is **`sluice-rss`**; the product and the binary are still called Sluice.

### Availability (checked 2026-12-21)

**Sluice (server): usable, with one wrinkle.**

- No RSS reader or feed aggregator called Sluice turned up in a web search.
- The `sluice` crate on crates.io is taken (an async byte-buffer library, about 18 million downloads). This only matters if the server is ever published to crates.io; `sluiced`, `sluice-rss` and `sluice-server` are all free. The binary, container image and repo can still be called `sluice`.
- GitHub has several unrelated repos named `sluice` (the largest about 150 stars), none of them feed readers. No repos match `sluice-rss` or `sluice-reader`.

**Tailrace (app): clear.** No app on the US App Store has the word in its name.

**Rejected**: Eddy for the app (an HR app has the exact name, and "Eddy: Save & Read Later" sits in the News category); Millrace, Penstock, Leat, Rill and Spillway (all taken on the App Store); Winnow, Tarn, Granary and Weir for the server (taken or reserved on crates.io).

Limits of this check: US App Store search only, top 25 results per term; no trademark search.

## Decisions made

| Area | Choice |
|---|---|
| Server language | Rust |
| Database | SQLite (WAL mode, FTS5 for search), one file on a volume |
| APIs | Native API, plus Miniflux-compatible and Google Reader-compatible layers |
| Beyond Miniflux | Rules, full-text reader mode, AI triage, summaries and digests, Hacker News digests, delivery budgets, retention, built-in feed catalog |
| AI | Bring your own LLM: any OpenAI-compatible endpoint. No provider is built in, and AI features are off until one is configured |
| Hosting | `https://sluice.kylefontenot.com` is the main endpoint, and the address given to Tailrace |
| Runtime | Rootless Podman on this machine, as a systemd user service defined with Quadlet. Public releases are a container image on GitHub (GHCR) |
| iOS build | On the owner's Mac with Xcode, using free Apple ID signing. No paid Apple Developer membership until the project is a real product contender |
| Cost | Free wherever possible: no paid services are required to build, run or use any 1.0 feature |
| Repos and licenses | Two repos. `sluice-rss`: public, `MIT OR Apache-2.0`, never monetised. `tailrace`: private, proprietary (all rights reserved), to keep the option of charging for the app later |
| Lemmy | Community and user channels through the public API v3, with scores, `min_score` windows and NSFW filtering (2026-12-22) |
| Reddit | Set aside (2026-12-22): Reddit closed its feeds and public API in late 2026. Reddit input is recognised and answered with a Lemmy suggestion; existing channels are kept but not polled. The OAuth fetcher stays for a possible paid-key option after 1.0 |

## Architecture

```
            ┌────────────────────────── Sluice (one container) ─────────────────────────┐
 RSS/Atom   │  Sources ─► Fetch ─► Parse ─► Dedup ─► Rules ─► Extract ─► AI triage      │
 JSON Feed ─┤  (adapters)                                                  │            │
 Hacker News│                                                              ▼            │
            │  Scheduler ── Digest jobs ── Retention ── Budgeter ──►  SQLite (+FTS5)    │
            │                                                              │            │
            │  API:  /api/v1 (native)   /v1 (Miniflux)   /reader/api/0 (Google Reader)  │
            └───────────────┬──────────────────┬───────────────────┬────────────────────┘
                            │                  │                   │
                        Tailrace        Miniflux clients     Reeder, NetNewsWire
                       (full features)   (curated stream)     (curated stream)
```

### Data model: channels and Feeds (2026-12-22)

Categories are gone. A **channel** is one input stream (an RSS/Atom/JSON feed, or the "Saved pages" and "Digests" pseudo-channels) and owns everything about fetching: URL, full-text and scraper settings, icon, errors, retention, the AI triage default. A **Feed** is a user-made set of channels, read as one; a channel can be in many Feeds or none. Each membership carries `weight`, `ai_triage` and `position`; each Feed carries `use_proportions`, `order` (chronological, diverse, strictly diverse) and `allow_quantity_overflow`. Every user always has at least one Feed. `GET /api/v1/feeds/{id}/stream` composes a Feed's timeline from those settings (`sluice-compose`), with a cursor; `GET /entries?feed_id=` stays plain chronological.

**Channel types (2026-12-22).** Migration 0009 gives channels a `channel_type` (`rss` for every existing one, or `website`, `reddit`, `youtube`, `github`, `hackernews`, `mastodon`, `bluesky`), a JSON `config` and a `fetch_state`, and entries an `engagement`. `rss` channels keep the feed pipeline unchanged; the others are fetched by `sluice-channels` and their posts enter the same pipeline (sanitising, dedup, rules, full text, AI). API kinds return their window's posts on every poll, so posts seen again only get their engagement refreshed. Adding a channel is lookup (offline recognition, directory search for bare names), preview (resolve and fetch, nothing stored) and subscribe. The composer ranks within a channel by `score + 3·ln(1 + engagement)`; an AI relevance score is meant to join that sum later. Reddit is read through app-only OAuth once the user stores an installed-app client id (`PUT /api/v1/integrations`); it couldn't be tested live without one.

Migration 0008 renames `feeds` to `channels` and `categories` to `Feeds` in place (entries are never copied), turns each channel's category into a membership, copies category retention onto the channels, maps rule and digest scopes, and resets sync cursors. The compatibility APIs keep their wire formats: Miniflux sees one category per channel (its home Feed), Google Reader sees Feeds as labels. See `docs/API.md`.

### Rust stack

- `tokio` + `axum` for HTTP, `reqwest` for fetching, `feed-rs` for RSS/Atom/JSON Feed parsing
- `sqlx` (SQLite) with embedded migrations
- A readability crate for article extraction, `ammonia` for HTML sanitising
- `argon2` for password hashing
- Cargo workspace: `sluice-core` (domain, config), `sluice-store` (SQLite, migrations), `sluice-api` (HTTP), `sluice-server` (the `sluice` binary). `sluice-sources` and `sluice-ai` are added when phases 1 and 5 need them

### Entry pipeline

Each stage is cheap before expensive, so the LLM only sees what survives the earlier stages.

1. **Fetch**: conditional GET (ETag, Last-Modified), per-host rate limits, exponential backoff on errors, adaptive polling interval based on how often a feed actually posts.
2. **Parse and normalise**: canonical URL (tracking parameters stripped), sanitised HTML, detected language, word count.
3. **Dedup**: by GUID, canonical URL and a title/content fingerprint, so the same story from two feeds becomes one entry with two sources.
4. **Rules** (deterministic): match on feed, category, title, author, URL, body or regex. Actions: mute, tag, star, boost, demote, notify, skip AI, force full text.
5. **Extract**: fetch and clean the full article where the feed only gives a teaser. Per-feed toggle, with optional CSS selector overrides.
6. **AI triage**: classify as keep / ad or sponsored / low value, with a one-line reason and a confidence score.
7. **Score and store**: final score feeds the budgeter.

### AI triage, summaries and digests

- **Nothing is silently deleted.** Filtered entries go to a "Filtered" bin with the reason shown. Rescuing or confirming one is stored as feedback and reused as examples for that feed, so the filter learns your taste.
- **Thresholds per feed**: off, flag only, or auto-hide above a confidence level.
- **Cost control**: verdicts cached by content hash, heuristics first (for example "sponsored" markers), a monthly budget cap, and batching.
- **Bring your own LLM**: Sluice talks to any OpenAI-compatible chat completions endpoint (a hosted provider, Ollama, llama.cpp, LM Studio, llama-swap and so on). Configuration is a base URL, an optional API key, and a model name for each job type (triage, summary, digest), so a small model can do triage and a larger one digests. Sluice never installs, starts or manages a model in 1.0; it only calls the endpoint it is given.
- **First target**: the llama-swap instance already running on this machine. From inside the container the host is reached as `host.containers.internal`, llama-swap listens only on the host's `127.0.0.1:8012`, so the Sluice container runs on pasta with `--map-host-loopback`, which makes `http://host.containers.internal:8012/v1` reach it without changing llama-swap. Tested 2026-12-21.
- **Off by default, degrades cleanly**: with no endpoint configured, the server is a complete reader with rules, budgets and retention; AI stages are skipped. If the endpoint is down, entries pass through untriaged and are retried later rather than blocked.
- **Built for small models**: short prompts, a strict JSON verdict with tolerant parsing (not every endpoint supports structured output), and a "test connection" check that runs a sample triage and reports whether the model's output is usable.
- **Entry summaries**: on demand from the app, or automatic for entries over a word count.
- **Digests**: a job with a scope (feed, category, subreddit, Hacker News), a window (last 24 hours, 7 days, custom) and a schedule. The output is stored as an ordinary entry in a "Digests" feed, which means it also shows up in Miniflux and Google Reader clients.

### Hacker News (and Reddit later)

Source adapters sit behind one trait, so these are not special cases in the pipeline.

- **Hacker News**: official Firebase API for items and comments, Algolia search API for "top stories in a time window". No credentials needed.
- Digest content: top N posts by score in the window, each with a summary of the linked article and the discussion, then an overall "what happened" paragraph.
- **Reddit is postponed.** Top posts in a window plus comments need the OAuth API, which means an account and a registered app. The adapter trait leaves room for it after 1.0. A subreddit's public RSS feed can still be added like any other feed, and a digest over that feed would cover post titles and bodies, just not comments or scores.

### Feed catalog and discovery

Sluice knows good feeds, so adding more does not start with hunting for URLs.

- **Bundled catalog**: a versioned data file in the repo, compiled into the binary. Each entry has a title, feed URL, site URL, topic, tags, language, a one-line description, and typical posts per week.
- **Browse and search** by topic in Tailrace, with one-tap subscribe. Posts per week is shown up front, so the effect on the river is visible before subscribing.
- **Suggestions**: "more like what you read", ranked from the tags of feeds you subscribe to and star from. Works without an LLM; if one is configured it can improve the ranking.
- **Add by URL**: paste any site address and Sluice finds its feeds (link tags, then common paths).
- **Kept healthy**: a CI job fetches every catalog feed and flags dead or moved ones. The server can optionally pull a newer catalog from a URL, so the list improves without a server upgrade.
- The seed catalog has to be assembled and every URL verified by fetching it; none will be added from memory alone.

**Scope.** The public catalog aims wide: every mainstream topic, a few dozen good feeds each. Within it, these topics get the most depth first, because they are the first user's own interests and double as a starter pack:

| Area | Topics |
|---|---|
| Tech | Tech news, programming news, Svelte |
| Games | Video game news, board games |
| News | Important world news, New York Times, common editorials and opinion |
| Making | DIY, woodworking fundamentals, contractor and building trades, learning fundamentals generally |
| Hobbies | Keyboards |
| Drag | RuPaul's Drag Race, Dragula, drag queen news and drama |

**Twitter/X is a gap.** It has no RSS, its API is paid, and the unofficial bridges are unreliable, so "drag drama from Twitter" has the same problem as Reddit digests and is postponed with it. What can stand in for it in 1.0, all free and account-less: drag news sites and blogs, the public RSS feeds of the relevant subreddits, YouTube channel feeds (every channel has one), and Bluesky profiles (which have RSS).

### Delivery budgets and mix

The problem: one feed posting 80 times a day drowns a blog that posts monthly.

- Every feed and category has a **weight** and optional **caps** (for example "at most 5 a day", "at most 20% of the river").
- The server builds a **river** ("Today"): a daily budget of N entries, allocated by weight, filled with each feed's highest-scoring entries. Overflow is not lost; it stays in the feed's own view, just out of the river.
- **Server and client work together**: the server's weights and caps decide what is delivered and in what rank. The app can then apply a local **mix profile** over what it has synced (for example "commute: short reads, no video" or "weekend: long reads first") without a round trip. Profiles are saved to the server so they follow you across devices.
- Compat clients see the river as a category, plus normal per-feed views.

### Retention

Policies set globally or per channel (categories were folded into per-channel policies by migration 0008); the most specific wins.

- Keep for N days, keep the last N entries, or expire unread after N days
- **Stale on arrival**: when subscribing to a feed, entries older than a cutoff are archived immediately instead of flooding the unread count
- Starred and saved entries are never removed; full-text bodies can be dropped earlier than metadata
- Deletions leave tombstones for a while so clients sync them, followed by a periodic vacuum

### APIs

| Surface | Path | For | Notes |
|---|---|---|---|
| Native | `/api/v1/…` | Tailrace | Everything: delta sync, rules, budgets, digests, filtered bin, device registration |
| Miniflux-compatible | `/v1/…` with `X-Auth-Token` | Miniflux clients | Feeds, categories, entries, status and star changes, OPML |
| Google Reader-compatible | `/accounts/ClientLogin`, `/reader/api/0/…` | Reeder, NetNewsWire and others | Subscriptions, tags, stream contents, item IDs, edit-tag |

All three are thin layers over the same core, so they cannot drift apart.

**The honest limit of compatibility**: Miniflux and Google Reader have no concept of triage verdicts, budgets or digests, so those clients cannot configure them. They simply see the already-curated result: filtered entries appear as removed, digests appear as entries, the river appears as a category. Full control lives in Tailrace.

**Native sync**: every change gets a monotonically increasing sequence number. The client sends its last cursor and gets everything since, including tombstones. Read and star changes made offline are queued and replayed.

### Auth and notifications

- Single user in practice, multi-user in the schema. Argon2 passwords, revocable API tokens per device.
- **Notifications are out of scope for 1.0**, by decision; they will be designed when they are wanted. The only provision made now is that the rule engine has a `notify` action that is recorded but does nothing, so rules written today will not need rewriting. Options noted for later: local notifications on background refresh, webhook and ntfy sinks on the server, and APNs once there is a paid Apple membership.

### Deployment

- One small container, one volume at `/data`, configuration by environment variables, `/healthz` endpoint
- **Distribution**: multi-arch image published to GHCR by GitHub Actions on each tagged release. The README documents Quadlet first, with `podman run` and Compose equivalents.
- **On this machine**: rootless Podman under a systemd user service, defined by a Quadlet file in `~/.config/containers/systemd/`. Lingering is enabled for the user so it runs without a login session.

  The units live in `deploy/quadlet/` (Sluice, its data volume, and the tunnel); `make install` copies them into place. See `deploy/README.md`.

- **Public endpoint**: `https://sluice.kylefontenot.com`, served through a Cloudflare Tunnel that points at the Sluice instance on this machine. `cloudflared` runs as a second Quadlet container beside Sluice; Cloudflare terminates TLS, so no ports are opened on the home connection. Sluice is published on the host's `127.0.0.1:8090` only (8080 is taken by OpenWebUI), and the tunnel's hostname points at `http://host.containers.internal:8090`.
- Because the endpoint is public: login rate limiting, revocable per-device tokens, and no unauthenticated routes except `/healthz`.
- Backups: copy the SQLite file, or Litestream for continuous replication
- A minimal web admin page (feeds, rules, logs, OPML import/export) comes later; it is not a reader

## iOS app (Tailrace)

- SwiftUI, with GRDB (SQLite) as the local store, mirroring the server's sync model
- **Design direction**: inspired by lire's main feed and settings, not a clone of it. What is being borrowed is the restraint:
  - The main feed is a plain, native list: title first, then source and age, a short excerpt, and a small thumbnail when there is one. No cards, no hero images, no custom chrome.
  - Density over decoration, standard system type and controls, light and dark following the system.
  - Settings are ordinary grouped iOS settings lists, with sensible defaults so most people never open them.
  - Tailrace's own features (river, digests, filtered bin, mix profiles) get their own design and are added without cluttering the list: a small reason label on filtered entries, a digest marked by one glyph, the mix control behind a single toolbar button.
  - Before building, study lire directly on a device; this direction comes from its store listing and reviews, not from screenshots.
- **Views**: Today (the river), Feeds, Saved (read later), Digests, Starred, Filtered bin, Discover (the feed catalog), Search
- **Reader**: server-extracted full text, readable offline, summary on demand, typography settings
- **Controls**: mix sliders and profiles, rules editor, per-feed settings (triage level, retention, full text)
- **Save for later**: a reading list separate from stars, with options in settings: which swipe saves and which stars, whether reading a saved article takes it off the list, and whether saved articles are downloaded for offline reading. The server keeps saved entries out of retention and fetches their full text when saved
- **System integration**: background refresh, share extension to subscribe from Safari or save any page for later; widgets later
- **Free signing, accepted as is**: the app is installed from Xcode with a free Apple ID and re-installed every 7 days. No TestFlight or App Store work until the project is a real product. Whether the share extension and widgets work under free signing needs confirming when they are built.
- **Onboarding**: server URL (for example `sluice.kylefontenot.com`) plus token, or scan a QR code shown by the server

## Phases

| # | Milestone | Outcome |
|---|---|---|
| 0 | Scaffold (done 2026-12-21) | `sluice-rss` repo (`server/`, `deploy/`, `docs/`) and `tailrace` repo, CI, container build, migrations, Quadlet units, Tailrace connection screen |
| 1 | Core server (done 2026-12-21) | Subscribe, fetch, parse, store, native API, OPML import, runs in a container |
| 2 | Compat APIs (done 2026-12-21) | Miniflux and Google Reader layers. **The server is usable day to day with an existing app from here on** |
| 3 | Curation basics (done 2026-12-21) | Dedup, rules, full-text extraction, retention, feed catalog and add-by-URL discovery |
| 4 | Tailrace MVP | Sync, Today, Feeds, Discover, reader, offline, read and star state |
| 5 | AI (server side done 2026-12-22) | OpenAI-compatible client, triage with filtered bin and feedback, entry summaries, digests, Hacker News adapter |
| 6 | Budgets | River budgeter, mix profiles in the app |
| 7 | Polish | Web admin, widgets, share extension, public image and docs on GitHub |

Catalog notes: 305 feeds in 29 topics, all verified 2026-12-21 (`server/catalog/check.py`; a weekly CI job repeats it). Reddit blocks feed requests from this server's address (429 or an empty 404 for every subreddit), so subreddit feeds were left out of the catalog; drag coverage leans on news sites, YouTube and Bluesky instead. YouTube's feed endpoint returns 503 now and then; Sluice retries and backs off, and the check treats it as flaky, not dead.

Added after phase 3 (2026-12-22): **save for later**, a reading list separate from stars. Saved entries are kept by retention and get their full article fetched; any web page can be saved by URL (`POST /api/v1/saved`), and Miniflux's save button feeds the same list.

Phase 5 server side (2026-12-22): triage, summaries, feed and Hacker News digests, feedback and the connection test are in the native API (see `docs/API.md`). Tested against the local llama-swap: `qwen3.6` spends all its tokens thinking and returns no answer, while the `qwen3.6-fast` alias (thinking off) triages a batch of six entries in a few seconds. On 130 live entries from The Verge, 9to5Mac and Engadget it hid 8: six deal roundups, a gift guide and a sponsored column. That was after the prompt was changed so a sponsor line inside real content counts as keep; the first version also hid sponsored podcast episodes. Still to do: the app's screens for all of it (phase 4), and a cost guard beyond the daily call limit for paid endpoints.

Left out of phase 3, to pick up later: the rule actions *tag* and *notify* (tags need their own model; notifications are postponed), dropping full-text bodies earlier than metadata, and per-host rate limits with adaptive polling intervals.

Phases 1 to 3 need nothing from Apple, and phase 2 is placed early on purpose: it lets real clients test the server before the app exists. The server is developed on Linux; the app on the Mac.

## After 1.0

- **Managed local models**: an option for Sluice to install and run llama-swap itself and download small models, so AI features work with no external endpoint. Because llama-swap is OpenAI-compatible, this is a setup convenience on top of the existing client, not a second code path.
- **Reddit digests** with comments (subreddit channels with scores, through app-only OAuth, exist since 2026-12-22).
- **Twitter/X source**, if a free and reliable way to read it exists by then.
- **Political bias index**: label news and opinion sources and articles by political lean, so the river can be balanced or filtered by it.
- **Notifications**, designed when wanted.
- **Paid Apple Developer membership**, once the project is a real product contender: APNs push, TestFlight, App Store release.
- Fever API, if a client that needs it turns up.

## Open questions

None blocking. Phase 0 can start.
