-- Data API brokers ("data providers"): Instagram, TikTok and Reddit read
-- through a third-party data API with the owner's own key.
--
-- Keys and settings live in `integrations` (anyapi_api_key,
-- brightdata_api_key, broker_spend_cap_usd, ...); never returned by the
-- API. Reddit channels whose config names a `broker` are polled again
-- (Store::due_channels); the others stay set aside.

-- One row per call made to a broker, successful or not: what the monthly
-- caps and the usage meter count.
CREATE TABLE broker_usage (
    id           INTEGER PRIMARY KEY,
    user_id      INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    broker       TEXT    NOT NULL,
    -- The broker's name for the call (`instagram.user_posts`).
    sku          TEXT    NOT NULL,
    -- poll, preview, test or refresh.
    purpose      TEXT    NOT NULL,
    channel_id   INTEGER REFERENCES channels (id) ON DELETE SET NULL,
    -- What was asked, for people (`Instagram @nasa posts`).
    request      TEXT    NOT NULL,
    items        INTEGER NOT NULL DEFAULT 0,
    -- Records billed against a record allowance (free tiers).
    records      INTEGER NOT NULL DEFAULT 0,
    -- What the broker reported charging; NULL when it doesn't say.
    cost_usd     REAL,
    -- Sluice's worst-case estimate, counted when cost_usd is NULL.
    est_cost_usd REAL    NOT NULL DEFAULT 0,
    ok           INTEGER NOT NULL,
    error        TEXT,
    created_at   TEXT    NOT NULL
);
CREATE INDEX broker_usage_user_time ON broker_usage (user_id, created_at);

-- Images and videos Sluice keeps a copy of, because the broker's addresses
-- are signed and expire within about a day. Files live under the data
-- directory (media/<first two characters of token>/<token>); served at
-- /api/v1/media/{token}. Least recently used copies go first when a user is
-- over their quota.
CREATE TABLE media (
    id             INTEGER PRIMARY KEY,
    -- Random, unguessable: the address is the capability.
    token          TEXT    NOT NULL UNIQUE,
    user_id        INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    -- Stable name of what this is a copy of (`instagram:<post>:0`), so a
    -- later poll reuses the copy instead of downloading it again.
    source_key     TEXT    NOT NULL,
    mime_type      TEXT    NOT NULL,
    bytes          INTEGER NOT NULL,
    created_at     TEXT    NOT NULL,
    last_access_at TEXT    NOT NULL,
    UNIQUE (user_id, source_key)
);
CREATE INDEX media_user_access ON media (user_id, last_access_at);
