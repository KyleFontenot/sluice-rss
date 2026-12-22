-- Initial schema: users, tokens, categories, feeds, entries, full-text search
-- and the change log that native sync reads from.
--
-- Timestamps are UTC ISO-8601 text, e.g. 2026-12-21T18:00:00.000Z.
-- Booleans are INTEGER 0/1.

CREATE TABLE users (
    id            INTEGER PRIMARY KEY,
    username      TEXT    NOT NULL UNIQUE COLLATE NOCASE,
    password_hash TEXT    NOT NULL,
    is_admin      INTEGER NOT NULL DEFAULT 0,
    created_at    TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);

-- One row per device or client. Only a hash of the token is stored.
CREATE TABLE api_tokens (
    id           INTEGER PRIMARY KEY,
    user_id      INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    name         TEXT    NOT NULL,
    token_hash   TEXT    NOT NULL UNIQUE,
    created_at   TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    last_used_at TEXT,
    revoked_at   TEXT
);
CREATE INDEX api_tokens_user ON api_tokens (user_id);

CREATE TABLE categories (
    id      INTEGER PRIMARY KEY,
    user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    title   TEXT    NOT NULL,
    UNIQUE (user_id, title)
);

CREATE TABLE feeds (
    id              INTEGER PRIMARY KEY,
    user_id         INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    category_id     INTEGER REFERENCES categories (id) ON DELETE SET NULL,
    feed_url        TEXT    NOT NULL,
    site_url        TEXT,
    title           TEXT,
    -- Conditional GET state.
    etag            TEXT,
    last_modified   TEXT,
    -- Scheduling and error backoff.
    last_checked_at TEXT,
    next_check_at   TEXT,
    error_count     INTEGER NOT NULL DEFAULT 0,
    last_error      TEXT,
    created_at      TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    UNIQUE (user_id, feed_url)
);
CREATE INDEX feeds_next_check ON feeds (next_check_at);

CREATE TABLE entries (
    id           INTEGER PRIMARY KEY,
    user_id      INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    feed_id      INTEGER NOT NULL REFERENCES feeds (id) ON DELETE CASCADE,
    guid         TEXT    NOT NULL,
    url          TEXT    NOT NULL,
    title        TEXT    NOT NULL DEFAULT '',
    author       TEXT,
    content      TEXT    NOT NULL DEFAULT '',
    -- Fingerprint of normalised title and content, for cross-feed dedup.
    content_hash TEXT,
    published_at TEXT,
    created_at   TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    changed_at   TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    status       TEXT    NOT NULL DEFAULT 'unread' CHECK (status IN ('unread', 'read', 'removed')),
    starred      INTEGER NOT NULL DEFAULT 0,
    UNIQUE (feed_id, guid)
);
CREATE INDEX entries_user_status ON entries (user_id, status, published_at);
CREATE INDEX entries_feed_published ON entries (feed_id, published_at);
CREATE INDEX entries_content_hash ON entries (user_id, content_hash);

-- Full-text search over entries (external-content FTS5 table).
CREATE VIRTUAL TABLE entries_fts USING fts5 (
    title,
    content,
    content = 'entries',
    content_rowid = 'id',
    tokenize = 'porter unicode61'
);

CREATE TRIGGER entries_fts_insert AFTER INSERT ON entries BEGIN
    INSERT INTO entries_fts (rowid, title, content) VALUES (new.id, new.title, new.content);
END;
CREATE TRIGGER entries_fts_delete AFTER DELETE ON entries BEGIN
    INSERT INTO entries_fts (entries_fts, rowid, title, content) VALUES ('delete', old.id, old.title, old.content);
END;
CREATE TRIGGER entries_fts_update AFTER UPDATE OF title, content ON entries BEGIN
    INSERT INTO entries_fts (entries_fts, rowid, title, content) VALUES ('delete', old.id, old.title, old.content);
    INSERT INTO entries_fts (rowid, title, content) VALUES (new.id, new.title, new.content);
END;

-- Change log for native delta sync. `seq` only ever increases; a client keeps
-- the last seq it saw and asks for everything after it. Delete rows are the
-- tombstones; retention prunes old rows later.
CREATE TABLE changes (
    seq         INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id     INTEGER NOT NULL,
    object_type TEXT    NOT NULL CHECK (object_type IN ('entry', 'feed', 'category')),
    object_id   INTEGER NOT NULL,
    op          TEXT    NOT NULL CHECK (op IN ('upsert', 'delete')),
    at          TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);
CREATE INDEX changes_user_seq ON changes (user_id, seq);

CREATE TRIGGER entries_log_insert AFTER INSERT ON entries BEGIN
    INSERT INTO changes (user_id, object_type, object_id, op) VALUES (new.user_id, 'entry', new.id, 'upsert');
END;
-- Only user-visible columns: fetch bookkeeping must not flood the log.
CREATE TRIGGER entries_log_update
AFTER UPDATE OF url, title, author, content, published_at, status, starred ON entries BEGIN
    INSERT INTO changes (user_id, object_type, object_id, op) VALUES (new.user_id, 'entry', new.id, 'upsert');
END;
CREATE TRIGGER entries_log_delete AFTER DELETE ON entries BEGIN
    INSERT INTO changes (user_id, object_type, object_id, op) VALUES (old.user_id, 'entry', old.id, 'delete');
END;

CREATE TRIGGER feeds_log_insert AFTER INSERT ON feeds BEGIN
    INSERT INTO changes (user_id, object_type, object_id, op) VALUES (new.user_id, 'feed', new.id, 'upsert');
END;
CREATE TRIGGER feeds_log_update
AFTER UPDATE OF category_id, feed_url, site_url, title ON feeds BEGIN
    INSERT INTO changes (user_id, object_type, object_id, op) VALUES (new.user_id, 'feed', new.id, 'upsert');
END;
CREATE TRIGGER feeds_log_delete AFTER DELETE ON feeds BEGIN
    INSERT INTO changes (user_id, object_type, object_id, op) VALUES (old.user_id, 'feed', old.id, 'delete');
END;

CREATE TRIGGER categories_log_insert AFTER INSERT ON categories BEGIN
    INSERT INTO changes (user_id, object_type, object_id, op) VALUES (new.user_id, 'category', new.id, 'upsert');
END;
CREATE TRIGGER categories_log_update AFTER UPDATE ON categories BEGIN
    INSERT INTO changes (user_id, object_type, object_id, op) VALUES (new.user_id, 'category', new.id, 'upsert');
END;
CREATE TRIGGER categories_log_delete AFTER DELETE ON categories BEGIN
    INSERT INTO changes (user_id, object_type, object_id, op) VALUES (old.user_id, 'category', old.id, 'delete');
END;
