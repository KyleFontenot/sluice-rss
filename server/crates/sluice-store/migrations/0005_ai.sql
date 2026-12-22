-- Phase 5: bring-your-own-LLM triage, summaries and digests.

-- Per-user AI configuration. NULL fields fall back to the server's
-- SLUICE_AI_* environment variables.
CREATE TABLE ai_settings (
    user_id            INTEGER PRIMARY KEY REFERENCES users (id) ON DELETE CASCADE,
    -- OpenAI-compatible base URL, e.g. http://host.containers.internal:8012/v1
    base_url           TEXT,
    api_key            TEXT,
    triage_model       TEXT,
    summary_model      TEXT,
    digest_model       TEXT,
    -- Default for feeds that don't set their own: off, flag (label only) or
    -- hide (move to the Filtered bin above hide_confidence).
    triage_mode        TEXT    NOT NULL DEFAULT 'off' CHECK (triage_mode IN ('off', 'flag', 'hide')),
    hide_confidence    REAL    NOT NULL DEFAULT 0.8,
    -- Summarise new entries longer than this many words; 0 turns it off.
    auto_summary_words INTEGER NOT NULL DEFAULT 0,
    -- Most LLM calls a day, a guard against runaway cost on paid endpoints.
    daily_call_limit   INTEGER NOT NULL DEFAULT 2000,
    -- Entries first seen before this are never triaged (set when triage is turned on).
    triage_since       TEXT,
    updated_at         TEXT
);

-- NULL inherits the user's triage_mode.
ALTER TABLE feeds ADD COLUMN ai_triage TEXT CHECK (ai_triage IN ('off', 'flag', 'hide'));

-- Triage result. ai_state: NULL not looked at yet, 'done', 'failed' (after
-- retries) or 'skipped' (heuristics or rules decided).
ALTER TABLE entries ADD COLUMN ai_state TEXT;
ALTER TABLE entries ADD COLUMN ai_verdict TEXT;
ALTER TABLE entries ADD COLUMN ai_confidence REAL;
ALTER TABLE entries ADD COLUMN ai_reason TEXT;
ALTER TABLE entries ADD COLUMN ai_attempts INTEGER NOT NULL DEFAULT 0;
ALTER TABLE entries ADD COLUMN summary TEXT;

DROP TRIGGER entries_log_update;
CREATE TRIGGER entries_log_update
AFTER UPDATE OF url, title, author, content, published_at, status, starred, comments_url, enclosures,
                filtered_reason, saved_at, ai_verdict, summary ON entries BEGIN
    INSERT INTO changes (user_id, object_type, object_id, op) VALUES (new.user_id, 'entry', new.id, 'upsert');
END;

DROP TRIGGER feeds_log_update;
CREATE TRIGGER feeds_log_update
AFTER UPDATE OF category_id, feed_url, site_url, title, disabled, full_text, scraper_selector, ai_triage ON feeds BEGIN
    INSERT INTO changes (user_id, object_type, object_id, op) VALUES (new.user_id, 'feed', new.id, 'upsert');
END;

-- Verdicts by content, so the same text is never classified twice.
CREATE TABLE ai_verdicts (
    content_hash TEXT PRIMARY KEY,
    verdict      TEXT NOT NULL,
    confidence   REAL NOT NULL,
    reason       TEXT NOT NULL,
    created_at   TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
);

-- The user's corrections: rescuing an entry the AI hid, or marking one as
-- an ad. Recent ones for a feed are shown to the model as examples.
CREATE TABLE ai_feedback (
    id         INTEGER PRIMARY KEY,
    user_id    INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    feed_id    INTEGER NOT NULL REFERENCES feeds (id) ON DELETE CASCADE,
    entry_id   INTEGER REFERENCES entries (id) ON DELETE SET NULL,
    title      TEXT    NOT NULL,
    verdict    TEXT    NOT NULL CHECK (verdict IN ('keep', 'ad', 'low_value')),
    created_at TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
    UNIQUE (user_id, entry_id)
);
CREATE INDEX ai_feedback_feed ON ai_feedback (feed_id, id);

CREATE TABLE ai_usage (
    user_id           INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    day               TEXT    NOT NULL,
    calls             INTEGER NOT NULL DEFAULT 0,
    prompt_tokens     INTEGER NOT NULL DEFAULT 0,
    completion_tokens INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (user_id, day)
);

-- Digest jobs. Output goes into the user's 'digest' feed as ordinary entries.
CREATE TABLE digests (
    id                 INTEGER PRIMARY KEY,
    user_id            INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    name               TEXT    NOT NULL,
    scope              TEXT    NOT NULL CHECK (scope IN ('all', 'category', 'feed', 'hackernews')),
    feed_id            INTEGER REFERENCES feeds (id) ON DELETE CASCADE,
    category_id        INTEGER REFERENCES categories (id) ON DELETE CASCADE,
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
CREATE INDEX digests_due ON digests (next_run_at) WHERE enabled = 1;
