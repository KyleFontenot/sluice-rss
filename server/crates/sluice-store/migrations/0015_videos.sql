-- YouTube videos (from YouTube channels, or any entry linking to a video):
-- what the watch page says about them, looked up once per new entry.
--   video_kind:       'video', 'short', 'live' (streaming now) or 'upcoming'
--                     (a scheduled stream or premiere); NULL when the entry
--                     is not a video or was not looked at yet.
--   duration_seconds: the video's length; NULL when unknown (live, upcoming).
--   video_checked_at: when the watch page was read (also set for YouTube
--                     links that turned out not to be videos).
--   video_attempts:   failed lookups, so a broken link isn't tried forever.
ALTER TABLE entries ADD COLUMN video_kind TEXT;
ALTER TABLE entries ADD COLUMN duration_seconds INTEGER;
ALTER TABLE entries ADD COLUMN video_checked_at TEXT;
ALTER TABLE entries ADD COLUMN video_attempts INTEGER NOT NULL DEFAULT 0;

-- Entries not looked at yet, newest first.
CREATE INDEX entries_video_pending ON entries (created_at) WHERE video_checked_at IS NULL;
-- Streams and premieres are looked at again until they are plain videos.
CREATE INDEX entries_video_live ON entries (video_checked_at)
    WHERE video_kind IN ('live', 'upcoming');

-- Sync clients see the lookup's result arrive. A trigger of its own, so the
-- shared entries_log_update trigger doesn't need replacing.
CREATE TRIGGER entries_log_video
AFTER UPDATE OF video_kind, duration_seconds ON entries
WHEN old.video_kind IS NOT new.video_kind OR old.duration_seconds IS NOT new.duration_seconds
BEGIN
    INSERT INTO changes (user_id, object_type, object_id, op) VALUES (new.user_id, 'entry', new.id, 'upsert');
END;
