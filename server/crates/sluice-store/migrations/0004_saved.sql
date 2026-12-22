-- Save for later: a reading list kept apart from stars, and a place for
-- pages saved from outside any feed.

-- When the entry was saved for later; NULL when it isn't. Saved entries are
-- never removed by retention, like starred ones.
ALTER TABLE entries ADD COLUMN saved_at TEXT;
CREATE INDEX entries_user_saved ON entries (user_id, saved_at) WHERE saved_at IS NOT NULL;

-- What a feed is: 'feed' is fetched from feed_url; 'saved' holds pages saved
-- by URL and 'digest' holds generated digests. Only 'feed' is ever fetched.
ALTER TABLE feeds ADD COLUMN kind TEXT NOT NULL DEFAULT 'feed' CHECK (kind IN ('feed', 'saved', 'digest'));

DROP TRIGGER entries_log_update;
CREATE TRIGGER entries_log_update
AFTER UPDATE OF url, title, author, content, published_at, status, starred, comments_url, enclosures,
                filtered_reason, saved_at ON entries BEGIN
    INSERT INTO changes (user_id, object_type, object_id, op) VALUES (new.user_id, 'entry', new.id, 'upsert');
END;
