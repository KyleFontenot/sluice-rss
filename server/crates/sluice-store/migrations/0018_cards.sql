-- Dashboard cards (weather, markets, sky, calendar, scores channels).
--
-- A card channel is a channel whose channel_type is one of the card types
-- (kind 'feed', polled like any other channel). Each card is an ordinary
-- entry (so Miniflux and Google Reader clients see its HTML fallback) plus
-- a row here with its structured data. A card is updated in place: the
-- same entry (by guid, e.g. 'weather:2026-12-22') gets new content and data
-- on each refresh, which bumps changed_at for sync without touching its
-- read state. Nothing here changes existing tables.

CREATE TABLE entry_cards (
    entry_id   INTEGER PRIMARY KEY REFERENCES entries (id) ON DELETE CASCADE,
    channel_id INTEGER NOT NULL REFERENCES channels (id) ON DELETE CASCADE,
    -- weather, weather_alert, markets, sky, calendar or scores
    card_type  TEXT    NOT NULL,
    -- What the card covers: a local date, a trading day, an alert's event.
    period     TEXT    NOT NULL,
    -- JSON
    data       TEXT    NOT NULL,
    updated_at TEXT    NOT NULL,
    -- When the card stops being current (end of its day, an alert's end).
    expires_at TEXT    NOT NULL
);
CREATE INDEX entry_cards_current ON entry_cards (channel_id, expires_at);

-- A channel's secret (a calendar's private ICS address): kept out of the
-- channel's config and feed_url, never returned by any API.
CREATE TABLE channel_secrets (
    channel_id INTEGER PRIMARY KEY REFERENCES channels (id) ON DELETE CASCADE,
    secret     TEXT    NOT NULL
);
