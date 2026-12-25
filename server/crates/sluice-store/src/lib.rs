//! SQLite storage for Sluice: connection setup, embedded migrations, and the
//! queries every API layer shares.

mod ai;
mod brokers;
mod cards;
mod changes;
mod channels;
mod digests;
mod discover;
mod entries;
mod events;
mod extras;
mod feeds;
mod icons;
mod integrations;
pub mod model;
mod newsletters;
mod retention;
mod rules;
mod saved;
#[cfg(test)]
mod store_tests;
mod stories;
mod stream;
mod tokens;
mod users;
mod videos;

pub use ai::{
    AiSettings, DIGEST_CHANNEL_URL, DIGEST_SCOPES, Digest, DigestInput, Feedback, NewDigestEntry,
    THINKING_MODES, TRIAGE_MODES, TriageCandidate, Usage, VERDICTS, next_digest_run,
};
pub use brokers::{
    BROKER_SPEND_CAP, BrokerCall, BrokerUsage, MediaRow, NewBrokerCall, broker_key_name,
    broker_preference_name, broker_record_cap_name, month_start,
};
pub use cards::{CardRow, NewCard};
pub use channels::{ChannelUpdate, UnreadCounts};
pub use digests::{
    BRIEFING_MAX_POSTS, BRIEFING_TYPE, CATCHUP_TYPE, CATCHUP_URL, ChannelDigest, DEFAULT_MAX_POSTS,
    DigestMeta, DigestPatch, DigestPost, DigestSchedule, DigestSection, FIRST_DIGEST_HOURS,
    MigratedTo, NewGeneratedEntry, RETRY_MINUTES, RankedPost, briefing_url, next_local_hour,
};
pub use discover::{
    DiscoverPost, DiscoverPrune, DiscoverSource, Edition, EditionItem, KEEP_SIGNALS_DAYS,
    NewDiscoverPost, NewDiscoverSource, NewEditionItem, NewSignal, PoolStats, SignalRow,
    SourceLink, UserSource,
};
pub use entries::{Direction, EntryFilter, EntryOrder, InsertedIds, MarkScope, UpsertOutcome};
pub use extras::Playback;
pub use feeds::{DEFAULT_FEED, FeedInput, FeedWithCounts, MembershipUpdate};
pub use integrations::{NASA_API_KEY, REDDIT_CLIENT_ID, REDDIT_DEVICE_ID};
pub use model::*;
pub use newsletters::{InboundSettings, NOTICES_KEPT, NewNotice, Notice};
pub use retention::{PruneReport, RetentionScope};
pub use rules::NewRule;
pub use saved::{NewPage, SAVED_CHANNEL_URL};
pub use stories::{Story, StoryEntry, StoryEntryChange, StoryMember, StoryStats};
pub use stream::{DigestHide, StreamFilter, StreamPost};
pub use videos::{SHORT_REASON, ShortsScope, VideoCandidate};

use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};

static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
    #[error("migration failed: {0}")]
    Migrate(#[from] sqlx::migrate::MigrateError),
    #[error("not found")]
    NotFound,
    #[error("{0}")]
    Conflict(String),
}

impl StoreError {
    /// The database was busy (locked by another writer): a transient
    /// condition worth retrying soon, not a problem with what was asked.
    pub fn is_busy(&self) -> bool {
        match self {
            Self::Database(sqlx::Error::Database(db)) => db
                .code()
                .and_then(|c| c.parse::<i32>().ok())
                // SQLITE_BUSY (5) and SQLITE_LOCKED (6), with extended codes
                .is_some_and(|c| matches!(c & 0xff, 5 | 6)),
            Self::Database(sqlx::Error::PoolTimedOut) => true,
            _ => false,
        }
    }

    /// Turns a UNIQUE constraint violation into `Conflict(message)`.
    fn unique(err: sqlx::Error, message: &str) -> Self {
        if let sqlx::Error::Database(db) = &err
            && db.is_unique_violation()
        {
            return Self::Conflict(message.to_owned());
        }
        Self::Database(err)
    }
}

pub type Result<T, E = StoreError> = std::result::Result<T, E>;

/// Handle to the database. Cheap to clone.
#[derive(Clone, Debug)]
pub struct Store {
    pool: SqlitePool,
}

impl Store {
    /// Opens (creating if needed) the database file at `path` and applies any
    /// pending migrations.
    pub async fn open(path: &Path) -> Result<Self, StoreError> {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true);
        Self::connect(options, 8).await
    }

    /// Opens a private in-memory database, for tests.
    pub async fn open_in_memory() -> Result<Self, StoreError> {
        // One connection only: every connection to `:memory:` is a separate database.
        Self::connect(SqliteConnectOptions::from_str("sqlite::memory:")?, 1).await
    }

    async fn connect(
        options: SqliteConnectOptions,
        max_connections: u32,
    ) -> Result<Self, StoreError> {
        let options = options
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .foreign_keys(true)
            .busy_timeout(Duration::from_secs(5))
            // Sorts and large transactions use temp storage; the container
            // image may have no writable temp directory.
            .pragma("temp_store", "memory");

        let pool = SqlitePoolOptions::new()
            .max_connections(max_connections)
            // Keep one connection alive: an in-memory database dies with its last connection.
            .min_connections(1)
            .idle_timeout(None)
            .connect_with(options)
            .await?;

        MIGRATOR.run(&pool).await?;
        tracing::debug!("database migrations applied");
        let store = Self { pool };
        // Old digest jobs become digest mode or briefing channels (0019).
        store.migrate_legacy_digests().await?;
        Ok(store)
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Starts a write transaction. `BEGIN IMMEDIATE` takes the write lock
    /// up front, waiting up to the busy timeout for other writers. A plain
    /// (deferred) `BEGIN` takes a read lock first (preparing the first
    /// statement can already read the schema), and SQLite can't wait when
    /// it then upgrades a read lock to a write lock while another
    /// connection writes: it fails at once with "database is locked"
    /// (SQLITE_BUSY, or SQLITE_BUSY_SNAPSHOT when the other write has
    /// committed), whatever the busy timeout. That happened when several
    /// channels were fetched at once right after startup.
    pub(crate) async fn begin_write(&self) -> Result<sqlx::Transaction<'static, sqlx::Sqlite>> {
        Ok(self.pool.begin_with("BEGIN IMMEDIATE").await?)
    }

    /// Cheap liveness check used by `/healthz`.
    pub async fn ping(&self) -> Result<(), StoreError> {
        sqlx::query("SELECT 1").execute(&self.pool).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn migrations_apply_and_schema_works() {
        let store = Store::open_in_memory().await.unwrap();
        store.ping().await.unwrap();
        let pool = store.pool();

        sqlx::query("INSERT INTO users (username, password_hash) VALUES ('me', 'x')")
            .execute(pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO channels (user_id, feed_url) VALUES (1, 'https://example.com/feed.xml')",
        )
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO entries (user_id, channel_id, guid, url, title, content)
             VALUES (1, 1, 'g1', 'https://example.com/a', 'Woodworking joints', '<p>Dovetails and mortises</p>')",
        )
        .execute(pool)
        .await
        .unwrap();

        // Full-text index is kept in step by triggers.
        let (hits,): (i64,) =
            sqlx::query_as("SELECT count(*) FROM entries_fts WHERE entries_fts MATCH 'dovetails'")
                .fetch_one(pool)
                .await
                .unwrap();
        assert_eq!(hits, 1);

        // Every entry write lands in the change log the sync API reads from.
        let (changes,): (i64,) =
            sqlx::query_as("SELECT count(*) FROM changes WHERE object_type = 'entry'")
                .fetch_one(pool)
                .await
                .unwrap();
        assert_eq!(changes, 1);

        // Deleting the channel cascades to its entries and leaves a tombstone.
        sqlx::query("DELETE FROM channels WHERE id = 1")
            .execute(pool)
            .await
            .unwrap();
        let (left,): (i64,) = sqlx::query_as("SELECT count(*) FROM entries")
            .fetch_one(pool)
            .await
            .unwrap();
        assert_eq!(left, 0);
        let (tombstones,): (i64,) = sqlx::query_as(
            "SELECT count(*) FROM changes WHERE op = 'delete' AND object_type = 'entry'",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(tombstones, 1);
    }

    #[tokio::test]
    async fn duplicate_guid_in_same_channel_is_rejected() {
        let store = Store::open_in_memory().await.unwrap();
        let pool = store.pool();
        sqlx::query("INSERT INTO users (username, password_hash) VALUES ('me', 'x')")
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO channels (user_id, feed_url) VALUES (1, 'https://example.com/f')")
            .execute(pool)
            .await
            .unwrap();
        let insert = "INSERT INTO entries (user_id, channel_id, guid, url) VALUES (1, 1, 'same', 'https://example.com/a')";
        sqlx::query(insert).execute(pool).await.unwrap();
        assert!(sqlx::query(insert).execute(pool).await.is_err());
    }
}
