-- Feed icons (favicons). Stored once per distinct image, shared by every
-- feed that uses it; an icon's id changes when its bytes do.
CREATE TABLE icons (
    id         INTEGER PRIMARY KEY,
    -- Hex SHA-256 of `data`.
    hash       TEXT    NOT NULL UNIQUE,
    mime_type  TEXT    NOT NULL,
    data       BLOB    NOT NULL,
    created_at TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);

ALTER TABLE feeds ADD COLUMN icon_id INTEGER REFERENCES icons (id) ON DELETE SET NULL;
-- When Sluice last looked for the feed's icon, found or not.
ALTER TABLE feeds ADD COLUMN icon_checked_at TEXT;

CREATE INDEX feeds_icon ON feeds (icon_id);

-- A new icon is a change sync clients should see; checking for one isn't.
DROP TRIGGER feeds_log_update;
CREATE TRIGGER feeds_log_update
AFTER UPDATE OF category_id, feed_url, site_url, title, disabled, full_text, scraper_selector, ai_triage,
                icon_id ON feeds BEGIN
    INSERT INTO changes (user_id, object_type, object_id, op) VALUES (new.user_id, 'feed', new.id, 'upsert');
END;
