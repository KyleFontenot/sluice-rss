-- Rules gain the `words` match type: whole words or a phrase, ignoring
-- case, so "deal" no longer matches "ideal". SQLite can't change a CHECK
-- constraint in place, so the table is rebuilt; nothing references it.
CREATE TABLE rules_new (
    id          INTEGER PRIMARY KEY,
    user_id     INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    name        TEXT    NOT NULL,
    enabled     INTEGER NOT NULL DEFAULT 1,
    -- Scope: both NULL means every feed.
    feed_id     INTEGER REFERENCES feeds (id) ON DELETE CASCADE,
    category_id INTEGER REFERENCES categories (id) ON DELETE CASCADE,
    field       TEXT    NOT NULL CHECK (field IN ('title', 'author', 'url', 'content', 'any')),
    match_type  TEXT    NOT NULL CHECK (match_type IN ('contains', 'words', 'regex')),
    pattern     TEXT    NOT NULL,
    action      TEXT    NOT NULL CHECK (action IN ('mute', 'mark_read', 'star', 'boost', 'demote', 'full_text', 'skip_ai')),
    position    INTEGER NOT NULL DEFAULT 0,
    created_at  TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);

INSERT INTO rules_new (id, user_id, name, enabled, feed_id, category_id, field, match_type, pattern, action, position, created_at)
SELECT id, user_id, name, enabled, feed_id, category_id, field, match_type, pattern, action, position, created_at
FROM rules;

DROP TABLE rules;
ALTER TABLE rules_new RENAME TO rules;
CREATE INDEX rules_user ON rules (user_id, position);
