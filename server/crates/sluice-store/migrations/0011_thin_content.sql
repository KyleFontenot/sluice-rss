-- Thin entries: items whose feed text is next to nothing (a link
-- aggregator's "Comments" link, a one-line teaser). 1 when thin, 0 when
-- not, NULL when not looked at yet (entries stored before this column).
-- Thin entries get their article fetched automatically; attempts are
-- counted so a page that can't be read isn't tried forever.
ALTER TABLE entries ADD COLUMN thin INTEGER;
ALTER TABLE entries ADD COLUMN full_text_attempts INTEGER NOT NULL DEFAULT 0;
CREATE INDEX entries_thin_pending ON entries (published_at)
    WHERE thin = 1 AND full_text_at IS NULL;
