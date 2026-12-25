-- Discover: a daily edition of posts from sources the user doesn't follow,
-- an interest model learned from reactions, and channel recommendations.
-- Candidate posts live apart from entries: they never touch unread counts,
-- sync or the compatibility APIs.

-- The candidate pool's sources, shared by every user: the curated catalog
-- (`origin = 'catalog'`, `key` is the catalog id) and sources found through
-- users' own channels (`origin = 'linked'`, `key` is `linked:<address>`).
CREATE TABLE discover_sources (
    id              INTEGER PRIMARY KEY,
    key             TEXT NOT NULL UNIQUE,
    origin          TEXT NOT NULL DEFAULT 'catalog',
    kind            TEXT NOT NULL,
    title           TEXT NOT NULL,
    -- What a user would type to add it; resolved once into `spec`.
    input           TEXT NOT NULL,
    spec            TEXT,
    site_url        TEXT NOT NULL DEFAULT '',
    description     TEXT NOT NULL DEFAULT '',
    -- JSON arrays: interest ids (primary first) and tags.
    interests       TEXT NOT NULL DEFAULT '[]',
    tags            TEXT NOT NULL DEFAULT '[]',
    posts_per_week  REAL NOT NULL DEFAULT 0,
    icon_url        TEXT,
    fetch_state     TEXT,
    next_check_at   TEXT NOT NULL DEFAULT '1970-01-01T00:00:00.000Z',
    last_checked_at TEXT,
    last_error      TEXT,
    error_count     INTEGER NOT NULL DEFAULT 0,
    -- Retired from the catalog, or failing for weeks: no longer polled.
    disabled        INTEGER NOT NULL DEFAULT 0,
    created_at      TEXT NOT NULL
);
CREATE INDEX discover_sources_due ON discover_sources (disabled, next_check_at);

-- Linked sources: who they were found for, from where, how often.
CREATE TABLE discover_source_links (
    user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    source_id   INTEGER NOT NULL REFERENCES discover_sources(id) ON DELETE CASCADE,
    -- The user's channel that links to it most.
    from_title  TEXT NOT NULL,
    mentions    INTEGER NOT NULL DEFAULT 1,
    found_at    TEXT NOT NULL,
    PRIMARY KEY (user_id, source_id)
);

-- Addresses already probed for a feed (organic discovery), so each is
-- looked at once a month at most. Shared by every user.
CREATE TABLE discover_probes (
    address     TEXT PRIMARY KEY,
    probed_at   TEXT NOT NULL,
    found_key   TEXT
);

-- Candidate posts, newest kept a few weeks.
CREATE TABLE discover_posts (
    id              INTEGER PRIMARY KEY,
    source_id       INTEGER NOT NULL REFERENCES discover_sources(id) ON DELETE CASCADE,
    guid            TEXT NOT NULL,
    url             TEXT NOT NULL,
    title           TEXT NOT NULL DEFAULT '',
    author          TEXT,
    author_handle   TEXT,
    author_avatar   TEXT,
    -- Sanitised HTML, as entries.
    content         TEXT NOT NULL DEFAULT '',
    -- Extracted article, when fetched for the reader.
    full_content    TEXT,
    social          INTEGER NOT NULL DEFAULT 0,
    image           TEXT,
    comments_url    TEXT,
    enclosures      TEXT NOT NULL DEFAULT '[]',
    extra           TEXT,
    engagement      REAL,
    comment_count   INTEGER,
    words           INTEGER NOT NULL DEFAULT 0,
    -- JSON array of keywords (see sluice-discover's features).
    keywords        TEXT NOT NULL DEFAULT '[]',
    published_at    TEXT NOT NULL,
    fetched_at      TEXT NOT NULL,
    UNIQUE (source_id, guid)
);
CREATE INDEX discover_posts_published ON discover_posts (published_at);

-- A user's relation to a source: followed (with the channel it became),
-- hidden, or its follow prompt dismissed.
CREATE TABLE discover_user_sources (
    user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    source_id   INTEGER NOT NULL REFERENCES discover_sources(id) ON DELETE CASCADE,
    state       TEXT NOT NULL CHECK (state IN ('followed', 'hidden', 'dismissed')),
    channel_id  INTEGER,
    changed_at  TEXT NOT NULL,
    PRIMARY KEY (user_id, source_id)
);

CREATE TABLE discover_editions (
    id          INTEGER PRIMARY KEY,
    user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    number      INTEGER NOT NULL,
    created_at  TEXT NOT NULL,
    explore     REAL NOT NULL DEFAULT 0,
    seed        INTEGER NOT NULL DEFAULT 0,
    UNIQUE (user_id, number)
);

CREATE TABLE discover_edition_items (
    edition_id  INTEGER NOT NULL REFERENCES discover_editions(id) ON DELETE CASCADE,
    position    INTEGER NOT NULL,
    post_id     INTEGER NOT NULL REFERENCES discover_posts(id) ON DELETE CASCADE,
    mode        TEXT NOT NULL,
    -- JSON: the reason (see sluice-discover's edition::Reason).
    reason      TEXT NOT NULL,
    score       REAL NOT NULL DEFAULT 0,
    PRIMARY KEY (edition_id, position)
);
CREATE INDEX discover_edition_items_post ON discover_edition_items (post_id);

-- Reactions. `features` is a snapshot of what the post was about, so the
-- model outlives pruned posts. A signal is about a Discover post
-- (`post_id`, `source_id`) or one of the user's own entries
-- (`entry_id`, `channel_id`).
CREATE TABLE discover_signals (
    id          INTEGER PRIMARY KEY,
    user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    kind        TEXT NOT NULL,
    value       REAL NOT NULL,
    post_id     INTEGER REFERENCES discover_posts(id) ON DELETE SET NULL,
    source_id   INTEGER REFERENCES discover_sources(id) ON DELETE SET NULL,
    source_key  TEXT,
    entry_id    INTEGER,
    channel_id  INTEGER,
    title       TEXT NOT NULL DEFAULT '',
    features    TEXT NOT NULL DEFAULT '[]',
    created_at  TEXT NOT NULL
);
CREATE INDEX discover_signals_user ON discover_signals (user_id, created_at);
CREATE INDEX discover_signals_post ON discover_signals (user_id, post_id);

-- The user's edits to their interests: `mute` or `boost` a feature.
CREATE TABLE discover_interest_edits (
    user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    feature     TEXT NOT NULL,
    action      TEXT NOT NULL CHECK (action IN ('mute', 'boost')),
    created_at  TEXT NOT NULL,
    PRIMARY KEY (user_id, feature)
);

-- Feeds with adaptive proportions on (off unless listed).
CREATE TABLE discover_adaptive_feeds (
    user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    feed_id     INTEGER NOT NULL REFERENCES feeds(id) ON DELETE CASCADE,
    enabled_at  TEXT NOT NULL,
    PRIMARY KEY (feed_id)
);
