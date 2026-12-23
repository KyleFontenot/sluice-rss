-- Event channels (sluice-events): page_watch, price, webhook, releases and
-- earthquakes. Their posts are ordinary entries with a row in entry_cards
-- for their structured data (card_type page_change, price, price_drop,
-- release, earthquake, webhook), so nothing here changes existing tables.
--
-- What a channel's checker remembers between checks: a watched page's
-- text, a product's price history, the versions seen, the quakes posted.
-- Kept out of channels.fetch_state (it can be large, and channel rows are
-- read often); a webhook's token hash lives in channel_secrets.
CREATE TABLE event_state (
    channel_id INTEGER PRIMARY KEY REFERENCES channels (id) ON DELETE CASCADE,
    -- JSON
    state      TEXT    NOT NULL,
    updated_at TEXT    NOT NULL
);
