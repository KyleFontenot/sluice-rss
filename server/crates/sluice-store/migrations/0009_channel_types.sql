-- Channel types: a channel can be a plain feed ('rss', every channel so
-- far) or one of the kinds sluice-channels fetches (website, reddit,
-- youtube, github, hackernews, mastodon, bluesky). Values are validated in
-- code, not by a CHECK, so new kinds need no table rebuild.
ALTER TABLE channels ADD COLUMN channel_type TEXT NOT NULL DEFAULT 'rss';
-- The kind-specific configuration as JSON (ChannelConfig::config_json);
-- NULL for plain rss channels, whose only setting is feed_url.
ALTER TABLE channels ADD COLUMN config TEXT;
-- What the fetcher needs between polls (JSON FetchState); rss channels keep
-- using etag and last_modified.
ALTER TABLE channels ADD COLUMN fetch_state TEXT;

-- The raw engagement a source reports (Reddit score, HN points, likes...);
-- refreshed on every poll that still returns the post.
ALTER TABLE entries ADD COLUMN engagement REAL;

-- Feed composition reads each channel newest first by (published_at, id).
DROP INDEX entries_channel_published;
CREATE INDEX entries_channel_published ON entries (channel_id, published_at, id);

-- Per-user settings for outside services (e.g. reddit_client_id).
CREATE TABLE integrations (
    user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    key     TEXT    NOT NULL,
    value   TEXT    NOT NULL,
    PRIMARY KEY (user_id, key)
);

-- The type and config are part of the channel object sync clients hold.
DROP TRIGGER channels_log_update;
CREATE TRIGGER channels_log_update
AFTER UPDATE OF home_feed_id, feed_url, site_url, title, disabled, full_text, scraper_selector,
                ai_triage, icon_id, channel_type, config ON channels BEGIN
    INSERT INTO changes (user_id, object_type, object_id, op) VALUES (new.user_id, 'channel', new.id, 'upsert');
END;
