-- Fields the compat APIs expose: comment links, enclosures (podcasts, video)
-- and a per-feed disable switch.

ALTER TABLE entries ADD COLUMN comments_url TEXT;
-- JSON array of {"url", "mime_type", "size"}.
ALTER TABLE entries ADD COLUMN enclosures TEXT;
ALTER TABLE feeds ADD COLUMN disabled INTEGER NOT NULL DEFAULT 0;

CREATE INDEX entries_user_starred ON entries (user_id, starred) WHERE starred = 1;
CREATE INDEX entries_user_created ON entries (user_id, created_at);

-- Log changes to the new user-visible column too.
DROP TRIGGER entries_log_update;
CREATE TRIGGER entries_log_update
AFTER UPDATE OF url, title, author, content, published_at, status, starred, comments_url, enclosures ON entries BEGIN
    INSERT INTO changes (user_id, object_type, object_id, op) VALUES (new.user_id, 'entry', new.id, 'upsert');
END;

DROP TRIGGER feeds_log_update;
CREATE TRIGGER feeds_log_update
AFTER UPDATE OF category_id, feed_url, site_url, title, disabled ON feeds BEGIN
    INSERT INTO changes (user_id, object_type, object_id, op) VALUES (new.user_id, 'feed', new.id, 'upsert');
END;
