-- World news: stories (one event covered by several outlets) and their
-- member articles, for channels of channel_type 'worldnews'. Each story
-- with enough coverage has one entry (guid 'story:<id>') that is updated in
-- place as more outlets report. Only adds a column and new tables, so this
-- migration doesn't depend on any other after 0013 (numbered 0020 to land after 0018 and 0019).

-- How prominently clients and the Feed composer show an entry: 0 normal,
-- 1 notable, 2 top story (fading), 3 top story. Generic: any channel type
-- may set it; today only world news does.
ALTER TABLE entries ADD COLUMN prominence INTEGER NOT NULL DEFAULT 0;

-- Sync clients see a story fade (prominence alone changing). A trigger of
-- its own, so the shared entries_log_update trigger doesn't need replacing.
CREATE TRIGGER entries_log_prominence
AFTER UPDATE OF prominence ON entries
WHEN old.prominence IS NOT new.prominence
BEGIN
    INSERT INTO changes (user_id, object_type, object_id, op) VALUES (new.user_id, 'entry', new.id, 'upsert');
END;

CREATE TABLE stories (
    id              INTEGER PRIMARY KEY,
    user_id         INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    channel_id      INTEGER NOT NULL REFERENCES channels (id) ON DELETE CASCADE,
    -- The story's entry, once it has enough outlets.
    entry_id        INTEGER REFERENCES entries (id) ON DELETE SET NULL,
    -- AI-written neutral headline and synthesis of every outlet's
    -- coverage (plain text), and how many members it was written from.
    ai_headline     TEXT,
    ai_summary      TEXT,
    summary_members INTEGER NOT NULL DEFAULT 0,
    outlets_count   INTEGER NOT NULL DEFAULT 0,
    -- JSON array of the feed regions that carried it.
    regions         TEXT    NOT NULL DEFAULT '[]',
    importance      REAL    NOT NULL DEFAULT 0,
    prominence      INTEGER NOT NULL DEFAULT 0,
    -- Times the entry was updated because more outlets reported.
    update_count    INTEGER NOT NULL DEFAULT 0,
    -- Publication time of the first and the newest article.
    first_seen_at   TEXT    NOT NULL,
    updated_at      TEXT    NOT NULL,
    created_at      TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);
CREATE INDEX stories_channel_updated ON stories (channel_id, updated_at);
CREATE INDEX stories_entry ON stories (entry_id);

CREATE TABLE story_members (
    channel_id   INTEGER NOT NULL REFERENCES channels (id) ON DELETE CASCADE,
    -- The article's key within the channel: 'outlet:url'.
    guid         TEXT    NOT NULL,
    story_id     INTEGER NOT NULL REFERENCES stories (id) ON DELETE CASCADE,
    outlet       TEXT    NOT NULL,
    region       TEXT    NOT NULL,
    title        TEXT    NOT NULL,
    -- Plain-text description from the feed (shortened).
    text         TEXT    NOT NULL DEFAULT '',
    url          TEXT    NOT NULL,
    -- JSON array of links in the description.
    links        TEXT    NOT NULL DEFAULT '[]',
    published_at TEXT    NOT NULL,
    PRIMARY KEY (channel_id, guid)
);
CREATE INDEX story_members_story ON story_members (story_id);
