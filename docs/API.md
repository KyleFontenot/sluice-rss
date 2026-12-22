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
| `GET /tokens` / `POST /tokens` / `DELETE /tokens/{id}` | `{name}` to create | list (`current` marks yours) / 201 `{id, token}` / 204 |
| `GET /categories` | | `{categories: [{id, title, feed_count, unread_count}]}` |
| `POST /categories`, `PATCH /categories/{id}`, `DELETE /categories/{id}` | `{title}` | deleting moves its feeds to "Uncategorized" |
| `GET /feeds`, `GET /feeds/{id}` | | feeds with `unread_count`, `last_error` |
| `POST /feeds` | `{url, category_id?, title?}` | 201 feed. `url` may be a web page; Sluice finds its feed. 409 if already subscribed |
| `PATCH /feeds/{id}` | `{title?, feed_url?, site_url?, category_id?, disabled?}` | feed |
| `DELETE /feeds/{id}` | | 204 |
| `POST /feeds/{id}/refresh` | | checks now: `{result: updated|not_modified|failed, ...}` |
| `POST /feeds/refresh` | | 202, queues every feed |
| `POST /discover` | `{url}` | `{feeds: [{url, title, type}]}` |
| `GET /entries` | `status` (comma list of unread, read, removed), `starred`, `feed_id`, `category_id`, `q` (full-text), `before_id`, `after_id`, `order` (published, created, changed, id), `direction` (desc, asc), `limit` (≤1000), `offset` | `{total, entries}`, newest first by default |
| `GET /entries/{id}` | | entry |
| `POST /entries/state` | `{ids, status?, starred?}` | `{changed}`; for replaying offline changes, ≤5000 ids |
| `POST /entries/mark-read` | `{feed_id? or category_id?, before?}` | `{changed}`; `before` limits to entries first seen by then |
| `GET /sync` | `since` (cursor, 0 at first), `limit` (≤5000) | see below |
| `GET /opml` / `POST /opml` | OPML body to import | OPML / `{created, already_subscribed, invalid}` |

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
Upserts carry the full current object; deletions carry ids.

## Compatibility notes

What differs from Miniflux and FreshRSS:

- Feed icons aren't stored yet: icon endpoints answer 404.
- `GET /v1/entries/{id}/fetch-content` returns the stored content until
  full-text extraction arrives (phase 3).
- Deleting a category through the Miniflux API keeps its feeds (moved to
  "Uncategorized"); Miniflux itself deletes them.
- Sluice doesn't support per-item labels: Google Reader `edit-tag` with a
  label is accepted and ignored. Read, kept-unread and starred work.
- The Google Reader write token (`T`) is issued but not checked; requests
  are authenticated by the `Authorization` header, as in Miniflux.
- Sorting a Miniflux entry list by `status`, `title`, `author`,
  `category_id` or `category_title` falls back to publication time.
