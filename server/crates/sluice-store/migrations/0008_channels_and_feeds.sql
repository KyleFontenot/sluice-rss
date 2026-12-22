-- Channels and Feeds.
--
-- What used to be a "feed" (one input stream Sluice polls) is now a
-- *channel*; what used to be a "category" is now a *Feed*: a set of channels
-- the user puts together ("Morning", "Woodworking"), each with settings of
-- its own in that Feed. A channel can be in any number of Feeds, or none.
--
--   feeds (table)        -> channels
--   categories (table)   -> feeds
--   feeds.category_id    -> channels.home_feed_id (the Feed Miniflux and
--                           Google Reader clients see first; kept in step
--                           with the memberships by triggers below)
--   entries.feed_id      -> entries.channel_id
--   rules.feed_id        -> rules.channel_id
--   rules.category_id    -> rules.feed_id
--   ai_feedback.feed_id  -> ai_feedback.channel_id
--   digests scope 'feed' -> 'channel' (channel_id), 'category' -> 'feed' (feed_id)
--   retention scope 'feed' -> 'channel'; 'category' policies are copied
--                           onto each of the category's channels
--   changes object types 'feed' -> 'channel', 'category' -> 'feed', plus
--                           'membership' (object_id = feed, object_id2 = channel)
--
-- Every category becomes a Feed holding the channels it held. All data is
-- kept. The big tables (channels, entries) are only ever renamed in place,
-- never rebuilt: entries reference channels with ON DELETE CASCADE, so
-- dropping the old table would delete every entry. ALTER TABLE ... RENAME
-- rewrites the references in foreign keys, indexes and triggers.
--
-- channels.kind keeps its stored values ('feed', 'saved', 'digest') because
-- changing its CHECK constraint would mean rebuilding the channels table.
-- The code maps the stored 'feed' to the role name 'regular'.

-- 1. Triggers that are replaced below. The change-log triggers on entries are
--    dropped too, because the changes table they write to is rebuilt.
DROP TRIGGER feeds_log_insert;
DROP TRIGGER feeds_log_update;
DROP TRIGGER feeds_log_delete;
DROP TRIGGER categories_log_insert;
DROP TRIGGER categories_log_update;
DROP TRIGGER categories_log_delete;
DROP TRIGGER retention_feed_gone;
DROP TRIGGER retention_category_gone;
DROP TRIGGER entries_log_insert;
DROP TRIGGER entries_log_update;
DROP TRIGGER entries_log_delete;

-- 2. Renames, in place.
ALTER TABLE feeds RENAME TO channels;
ALTER TABLE categories RENAME TO feeds;
ALTER TABLE channels RENAME COLUMN category_id TO home_feed_id;
ALTER TABLE entries RENAME COLUMN feed_id TO channel_id;
ALTER TABLE rules RENAME COLUMN feed_id TO channel_id;
ALTER TABLE rules RENAME COLUMN category_id TO feed_id;
ALTER TABLE ai_feedback RENAME COLUMN feed_id TO channel_id;

DROP INDEX feeds_next_check;
CREATE INDEX channels_next_check ON channels (next_check_at);
DROP INDEX feeds_icon;
CREATE INDEX channels_icon ON channels (icon_id);
CREATE INDEX channels_home_feed ON channels (home_feed_id);
DROP INDEX entries_feed_published;
CREATE INDEX entries_channel_published ON entries (channel_id, published_at);
DROP INDEX ai_feedback_feed;
CREATE INDEX ai_feedback_channel ON ai_feedback (channel_id, id);

-- 3. Feed settings.
ALTER TABLE feeds ADD COLUMN position INTEGER NOT NULL DEFAULT 0;
-- Share the Feed out by the channels' weights.
ALTER TABLE feeds ADD COLUMN use_proportions INTEGER NOT NULL DEFAULT 1;
-- How the Feed is ordered. ("order" is an SQL keyword.)
ALTER TABLE feeds ADD COLUMN ordering TEXT NOT NULL DEFAULT 'diverse'
    CHECK (ordering IN ('chronological', 'diverse', 'strictly_diverse'));
-- Show more than a channel's share when there's nothing else to show.
ALTER TABLE feeds ADD COLUMN allow_quantity_overflow INTEGER NOT NULL DEFAULT 1;

-- Existing Feeds keep the order categories were listed in (by title).
UPDATE feeds SET position = (
    SELECT count(*) FROM feeds f2
    WHERE f2.user_id = feeds.user_id
      AND (f2.title < feeds.title COLLATE NOCASE
           OR (f2.title = feeds.title COLLATE NOCASE AND f2.id < feeds.id))
);

-- Every user has at least one Feed (Miniflux clients need a category).
INSERT INTO feeds (user_id, title, position)
SELECT u.id, 'Uncategorized', 0 FROM users u
WHERE NOT EXISTS (SELECT 1 FROM feeds f WHERE f.user_id = u.id);

-- 4. Memberships: which channels are in which Feed, with per-Feed settings.
CREATE TABLE feed_channels (
    feed_id    INTEGER NOT NULL REFERENCES feeds (id) ON DELETE CASCADE,
    channel_id INTEGER NOT NULL REFERENCES channels (id) ON DELETE CASCADE,
    -- Copied from the Feed, for the change log (the Feed may be gone when a
    -- membership is deleted along with it).
    user_id    INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    -- How much of the Feed this channel gets, relative to the others.
    weight     REAL    NOT NULL DEFAULT 1.0 CHECK (weight > 0),
    -- AI triage in this Feed only; NULL follows the channel's setting.
    ai_triage  TEXT    CHECK (ai_triage IN ('off', 'flag', 'hide')),
    position   INTEGER NOT NULL DEFAULT 0,
    created_at TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    PRIMARY KEY (feed_id, channel_id)
);
CREATE INDEX feed_channels_channel ON feed_channels (channel_id);
CREATE INDEX feed_channels_user ON feed_channels (user_id);

-- Each category's channels join the Feed it became, ordered by title. The
-- "Saved pages" and "Digests" pseudo-channels are in no Feed.
INSERT INTO feed_channels (feed_id, channel_id, user_id, position)
SELECT c.home_feed_id, c.id, c.user_id,
       row_number() OVER (PARTITION BY c.home_feed_id
                          ORDER BY COALESCE(c.title, c.feed_url) COLLATE NOCASE, c.id) - 1
FROM channels c
JOIN feeds f ON f.id = c.home_feed_id AND f.user_id = c.user_id
WHERE c.home_feed_id IS NOT NULL AND c.kind = 'feed';

-- 5. Retention: scopes are the user and channels. A category's policy is
--    copied onto each channel that was in it (pseudo-channels included),
--    under the channel's own settings. home_feed_id still holds the old
--    category here.
CREATE TABLE retention_new (
    user_id            INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    scope              TEXT    NOT NULL CHECK (scope IN ('user', 'channel')),
    scope_id           INTEGER NOT NULL,
    keep_read_days     INTEGER,
    expire_unread_days INTEGER,
    keep_last          INTEGER,
    stale_after_days   INTEGER,
    PRIMARY KEY (scope, scope_id)
);
INSERT INTO retention_new (user_id, scope, scope_id, keep_read_days, expire_unread_days,
                           keep_last, stale_after_days)
SELECT user_id, CASE scope WHEN 'feed' THEN 'channel' ELSE 'user' END, scope_id,
       keep_read_days, expire_unread_days, keep_last, stale_after_days
FROM retention WHERE scope IN ('user', 'feed');
INSERT INTO retention_new (user_id, scope, scope_id, keep_read_days, expire_unread_days,
                           keep_last, stale_after_days)
SELECT c.user_id, 'channel', c.id, r.keep_read_days, r.expire_unread_days, r.keep_last,
       r.stale_after_days
FROM retention r JOIN channels c ON c.home_feed_id = r.scope_id AND c.user_id = r.user_id
WHERE r.scope = 'category'
ON CONFLICT (scope, scope_id) DO UPDATE SET
    keep_read_days     = COALESCE(retention_new.keep_read_days, excluded.keep_read_days),
    expire_unread_days = COALESCE(retention_new.expire_unread_days, excluded.expire_unread_days),
    keep_last          = COALESCE(retention_new.keep_last, excluded.keep_last),
    stale_after_days   = COALESCE(retention_new.stale_after_days, excluded.stale_after_days);
DROP TABLE retention;
ALTER TABLE retention_new RENAME TO retention;

-- A home Feed always holds the channel (so pseudo-channels have none).
UPDATE channels SET home_feed_id = NULL
WHERE home_feed_id IS NOT NULL
  AND NOT EXISTS (SELECT 1 FROM feed_channels fc
                  WHERE fc.channel_id = channels.id AND fc.feed_id = channels.home_feed_id);

CREATE TRIGGER retention_channel_gone AFTER DELETE ON channels BEGIN
    DELETE FROM retention WHERE scope = 'channel' AND scope_id = old.id;
END;

-- 6. Digests: scope 'feed' (a Feed) or 'channel'. Nothing references the
--    table, so it is rebuilt.
CREATE TABLE digests_new (
    id                 INTEGER PRIMARY KEY,
    user_id            INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    name               TEXT    NOT NULL,
    scope              TEXT    NOT NULL CHECK (scope IN ('all', 'feed', 'channel', 'hackernews')),
    feed_id            INTEGER REFERENCES feeds (id) ON DELETE CASCADE,
    channel_id         INTEGER REFERENCES channels (id) ON DELETE CASCADE,
    window_hours       INTEGER NOT NULL DEFAULT 24,
    -- Local hour of day to run at, with the client's UTC offset.
    hour               INTEGER NOT NULL DEFAULT 7 CHECK (hour BETWEEN 0 AND 23),
    utc_offset_minutes INTEGER NOT NULL DEFAULT 0,
    every_days         INTEGER NOT NULL DEFAULT 1 CHECK (every_days >= 1),
    max_items          INTEGER NOT NULL DEFAULT 25,
    -- Hacker News only: stories below this score are left out.
    min_points         INTEGER NOT NULL DEFAULT 100,
    enabled            INTEGER NOT NULL DEFAULT 1,
    next_run_at        TEXT,
    last_run_at        TEXT,
    last_error         TEXT,
    last_entry_id      INTEGER REFERENCES entries (id) ON DELETE SET NULL,
    created_at         TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);
-- After the renames, digests.feed_id points at channels and
-- digests.category_id at feeds.
INSERT INTO digests_new (id, user_id, name, scope, feed_id, channel_id, window_hours, hour,
                         utc_offset_minutes, every_days, max_items, min_points, enabled,
                         next_run_at, last_run_at, last_error, last_entry_id, created_at)
SELECT id, user_id, name,
       CASE scope WHEN 'category' THEN 'feed' WHEN 'feed' THEN 'channel' ELSE scope END,
       category_id, feed_id, window_hours, hour, utc_offset_minutes, every_days, max_items,
       min_points, enabled, next_run_at, last_run_at, last_error, last_entry_id, created_at
FROM digests;
DROP TABLE digests;
ALTER TABLE digests_new RENAME TO digests;
CREATE INDEX digests_due ON digests (next_run_at) WHERE enabled = 1;

-- 7. The change log gains object types and a second id (a membership is
--    identified by its Feed and its channel).
CREATE TABLE changes_new (
    seq         INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id     INTEGER NOT NULL,
    object_type TEXT    NOT NULL CHECK (object_type IN ('entry', 'channel', 'feed', 'membership')),
    object_id   INTEGER NOT NULL,
    -- Memberships: the channel (object_id is the Feed).
    object_id2  INTEGER,
    op          TEXT    NOT NULL CHECK (op IN ('upsert', 'delete')),
    at          TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);
INSERT INTO changes_new (seq, user_id, object_type, object_id, op, at)
SELECT seq, user_id,
       CASE object_type WHEN 'feed' THEN 'channel' WHEN 'category' THEN 'feed' ELSE object_type END,
       object_id, op, at
FROM changes ORDER BY seq;
-- Sequence numbers keep climbing from where they were, even past rows that
-- compaction already removed.
INSERT INTO meta (key, value)
VALUES ('migration_0008_seq', COALESCE((SELECT seq FROM sqlite_sequence WHERE name = 'changes'), 0));
DROP TABLE changes;
ALTER TABLE changes_new RENAME TO changes;
CREATE INDEX changes_user_seq ON changes (user_id, seq);
INSERT INTO sqlite_sequence (name, seq)
SELECT 'changes', 0 WHERE NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = 'changes');
UPDATE sqlite_sequence
SET seq = max(seq,
              COALESCE((SELECT max(seq) FROM changes), 0),
              (SELECT CAST(value AS INTEGER) FROM meta WHERE key = 'migration_0008_seq'))
WHERE name = 'changes';
DELETE FROM meta WHERE key = 'migration_0008_seq';

-- A sync from 0 lists what the change log holds, so every channel, Feed and
-- membership gets an entry in their new shape.
INSERT INTO changes (user_id, object_type, object_id, op)
SELECT user_id, 'channel', id, 'upsert' FROM channels ORDER BY id;
INSERT INTO changes (user_id, object_type, object_id, op)
SELECT user_id, 'feed', id, 'upsert' FROM feeds ORDER BY id;
INSERT INTO changes (user_id, object_type, object_id, object_id2, op)
SELECT user_id, 'membership', feed_id, channel_id, 'upsert' FROM feed_channels
ORDER BY feed_id, channel_id;

-- Sync clients hold objects of the old shape: every existing cursor must
-- start over (`{"reset": true}`).
INSERT INTO meta (key, value)
VALUES ('tombstones_pruned_through', (SELECT COALESCE(max(seq), 0) + 1 FROM changes))
ON CONFLICT (key) DO UPDATE SET value = max(CAST(value AS INTEGER), excluded.value);

-- 8. Change-log triggers, for sync.
CREATE TRIGGER entries_log_insert AFTER INSERT ON entries BEGIN
    INSERT INTO changes (user_id, object_type, object_id, op) VALUES (new.user_id, 'entry', new.id, 'upsert');
END;
-- Only user-visible columns: fetch bookkeeping must not flood the log.
CREATE TRIGGER entries_log_update
AFTER UPDATE OF url, title, author, content, published_at, status, starred, comments_url, enclosures,
                filtered_reason, saved_at, ai_verdict, summary ON entries BEGIN
    INSERT INTO changes (user_id, object_type, object_id, op) VALUES (new.user_id, 'entry', new.id, 'upsert');
END;
CREATE TRIGGER entries_log_delete AFTER DELETE ON entries BEGIN
    INSERT INTO changes (user_id, object_type, object_id, op) VALUES (old.user_id, 'entry', old.id, 'delete');
END;

CREATE TRIGGER channels_log_insert AFTER INSERT ON channels BEGIN
    INSERT INTO changes (user_id, object_type, object_id, op) VALUES (new.user_id, 'channel', new.id, 'upsert');
END;
CREATE TRIGGER channels_log_update
AFTER UPDATE OF home_feed_id, feed_url, site_url, title, disabled, full_text, scraper_selector,
                ai_triage, icon_id ON channels BEGIN
    INSERT INTO changes (user_id, object_type, object_id, op) VALUES (new.user_id, 'channel', new.id, 'upsert');
END;
CREATE TRIGGER channels_log_delete AFTER DELETE ON channels BEGIN
    INSERT INTO changes (user_id, object_type, object_id, op) VALUES (old.user_id, 'channel', old.id, 'delete');
END;

CREATE TRIGGER feeds_log_insert AFTER INSERT ON feeds BEGIN
    INSERT INTO changes (user_id, object_type, object_id, op) VALUES (new.user_id, 'feed', new.id, 'upsert');
END;
CREATE TRIGGER feeds_log_update AFTER UPDATE ON feeds BEGIN
    INSERT INTO changes (user_id, object_type, object_id, op) VALUES (new.user_id, 'feed', new.id, 'upsert');
END;
CREATE TRIGGER feeds_log_delete AFTER DELETE ON feeds BEGIN
    INSERT INTO changes (user_id, object_type, object_id, op) VALUES (old.user_id, 'feed', old.id, 'delete');
END;

CREATE TRIGGER feed_channels_log_insert AFTER INSERT ON feed_channels BEGIN
    INSERT INTO changes (user_id, object_type, object_id, object_id2, op)
    VALUES (new.user_id, 'membership', new.feed_id, new.channel_id, 'upsert');
END;
CREATE TRIGGER feed_channels_log_update AFTER UPDATE OF weight, ai_triage, position ON feed_channels BEGIN
    INSERT INTO changes (user_id, object_type, object_id, object_id2, op)
    VALUES (new.user_id, 'membership', new.feed_id, new.channel_id, 'upsert');
END;
CREATE TRIGGER feed_channels_log_delete AFTER DELETE ON feed_channels BEGIN
    INSERT INTO changes (user_id, object_type, object_id, object_id2, op)
    VALUES (old.user_id, 'membership', old.feed_id, old.channel_id, 'delete');
END;

-- 9. A channel's home Feed is always one of its Feeds: the first it joins,
--    and when it leaves its home, the first of the rest (by Feed position).
CREATE TRIGGER feed_channels_home_insert AFTER INSERT ON feed_channels BEGIN
    UPDATE channels SET home_feed_id = new.feed_id
    WHERE id = new.channel_id AND home_feed_id IS NULL;
END;
CREATE TRIGGER feed_channels_home_delete AFTER DELETE ON feed_channels BEGIN
    UPDATE channels SET home_feed_id = (
        SELECT fc.feed_id FROM feed_channels fc JOIN feeds f ON f.id = fc.feed_id
        WHERE fc.channel_id = old.channel_id
        ORDER BY f.position, f.title COLLATE NOCASE, f.id LIMIT 1
    )
    WHERE id = old.channel_id AND (home_feed_id IS NULL OR home_feed_id = old.feed_id);
END;
