-- Phase 3: dedup, rules, full-text extraction and retention.

-- Dedup: canonical URL (tracking parameters stripped) and, in the existing
-- content_hash column, a fingerprint of the normalised title. A duplicate is
-- stored as removed with duplicate_of pointing at the entry it repeats.
ALTER TABLE entries ADD COLUMN canonical_url TEXT;
ALTER TABLE entries ADD COLUMN duplicate_of INTEGER REFERENCES entries (id) ON DELETE SET NULL;
-- Why an entry is in the Filtered bin (a rule, a duplicate, later AI triage).
ALTER TABLE entries ADD COLUMN filtered_reason TEXT;
-- Rule boosts and demotions; the budgeter ranks by it later.
ALTER TABLE entries ADD COLUMN score INTEGER NOT NULL DEFAULT 0;
ALTER TABLE entries ADD COLUMN skip_ai INTEGER NOT NULL DEFAULT 0;
-- Full text: when extracted, content holds the article and feed_content
-- keeps what the feed sent.
ALTER TABLE entries ADD COLUMN feed_content TEXT;
ALTER TABLE entries ADD COLUMN full_text_at TEXT;
-- Set when retention cleared the body; the row stays as a small stub so the
-- entry is never delivered again as new.
ALTER TABLE entries ADD COLUMN pruned_at TEXT;

CREATE INDEX entries_canonical ON entries (user_id, canonical_url);
CREATE INDEX entries_duplicate_of ON entries (duplicate_of) WHERE duplicate_of IS NOT NULL;
CREATE INDEX entries_filtered ON entries (user_id, created_at) WHERE filtered_reason IS NOT NULL;

ALTER TABLE feeds ADD COLUMN full_text INTEGER NOT NULL DEFAULT 0;
-- CSS selector for the article body, when automatic extraction picks wrong.
ALTER TABLE feeds ADD COLUMN scraper_selector TEXT;

DROP TRIGGER feeds_log_update;
CREATE TRIGGER feeds_log_update
AFTER UPDATE OF category_id, feed_url, site_url, title, disabled, full_text, scraper_selector ON feeds BEGIN
    INSERT INTO changes (user_id, object_type, object_id, op) VALUES (new.user_id, 'feed', new.id, 'upsert');
END;

DROP TRIGGER entries_log_update;
CREATE TRIGGER entries_log_update
AFTER UPDATE OF url, title, author, content, published_at, status, starred, comments_url, enclosures,
                filtered_reason ON entries BEGIN
    INSERT INTO changes (user_id, object_type, object_id, op) VALUES (new.user_id, 'entry', new.id, 'upsert');
END;

-- Deterministic rules, applied to new entries in `position` order.
CREATE TABLE rules (
    id          INTEGER PRIMARY KEY,
    user_id     INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    name        TEXT    NOT NULL,
    enabled     INTEGER NOT NULL DEFAULT 1,
    -- Scope: both NULL means every feed.
    feed_id     INTEGER REFERENCES feeds (id) ON DELETE CASCADE,
    category_id INTEGER REFERENCES categories (id) ON DELETE CASCADE,
    field       TEXT    NOT NULL CHECK (field IN ('title', 'author', 'url', 'content', 'any')),
    match_type  TEXT    NOT NULL CHECK (match_type IN ('contains', 'regex')),
    pattern     TEXT    NOT NULL,
    action      TEXT    NOT NULL CHECK (action IN ('mute', 'mark_read', 'star', 'boost', 'demote', 'full_text', 'skip_ai')),
    position    INTEGER NOT NULL DEFAULT 0,
    created_at  TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);
CREATE INDEX rules_user ON rules (user_id, position);

-- Retention policies. scope 'user' (scope_id = user id) sets the defaults;
-- 'category' and 'feed' override them, the most specific winning field by
-- field. NULL inherits; 0 means never.
CREATE TABLE retention (
    user_id            INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    scope              TEXT    NOT NULL CHECK (scope IN ('user', 'category', 'feed')),
    scope_id           INTEGER NOT NULL,
    keep_read_days     INTEGER,
    expire_unread_days INTEGER,
    keep_last          INTEGER,
    stale_after_days   INTEGER,
    PRIMARY KEY (scope, scope_id)
);
CREATE TRIGGER retention_feed_gone AFTER DELETE ON feeds BEGIN
    DELETE FROM retention WHERE scope = 'feed' AND scope_id = old.id;
END;
CREATE TRIGGER retention_category_gone AFTER DELETE ON categories BEGIN
    DELETE FROM retention WHERE scope = 'category' AND scope_id = old.id;
END;

-- Small key/value store for server bookkeeping.
CREATE TABLE meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
