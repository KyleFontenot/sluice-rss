-- Content channels (keyword watches, Wikipedia, APOD, podcasts, Letterboxd)
-- and podcast playback. Only adds tables, so it doesn't depend on any
-- migration after 0020.

-- Kind-specific structured data of an entry, as JSON with a `type` naming
-- its shape: a podcast episode's duration and chapters address, a review's
-- rating and poster, APOD's media, Wikipedia's events. Written by the
-- fetcher after the entry is stored, refreshed on later polls; native API
-- entries carry it as `extra`.
CREATE TABLE entry_extras (
    entry_id   INTEGER PRIMARY KEY REFERENCES entries (id) ON DELETE CASCADE,
    channel_id INTEGER NOT NULL REFERENCES channels (id) ON DELETE CASCADE,
    data       TEXT    NOT NULL,
    updated_at TEXT    NOT NULL
);
CREATE INDEX entry_extras_channel ON entry_extras (channel_id);

-- Sync clients see extras arrive and change.
CREATE TRIGGER entry_extras_log_insert
AFTER INSERT ON entry_extras
BEGIN
    INSERT INTO changes (user_id, object_type, object_id, op)
    SELECT user_id, 'entry', id, 'upsert' FROM entries WHERE id = new.entry_id;
END;
CREATE TRIGGER entry_extras_log_update
AFTER UPDATE OF data ON entry_extras
WHEN old.data IS NOT new.data
BEGIN
    INSERT INTO changes (user_id, object_type, object_id, op)
    SELECT user_id, 'entry', id, 'upsert' FROM entries WHERE id = new.entry_id;
END;

-- Where the user is in an episode (or any entry with audio or video), so
-- playback resumes on every device. Not part of the sync log: it changes
-- every few seconds while playing; clients read it with the entry or from
-- GET /api/v1/playback.
CREATE TABLE playback (
    entry_id   INTEGER PRIMARY KEY REFERENCES entries (id) ON DELETE CASCADE,
    user_id    INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    -- Seconds from the start.
    position   REAL    NOT NULL,
    -- The length the player saw, when known.
    duration   REAL,
    finished   INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT    NOT NULL
);
CREATE INDEX playback_user_updated ON playback (user_id, updated_at);
