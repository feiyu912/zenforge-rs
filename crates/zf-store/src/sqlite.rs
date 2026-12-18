//! SQLite-backed persistence for event logs and checkpoints.
//!
//! File databases are opened in WAL mode with `synchronous = NORMAL` and a
//! 5s busy timeout, so an external reader/writer does not immediately fail
//! with `SQLITE_BUSY` while the store holds the database.
//!
//! A single `rusqlite::Connection` is held behind an
//! `Arc<std::sync::Mutex<_>>`; every operation runs inside
//! `tokio::task::spawn_blocking` so the blocking SQLite call never occupies an
//! async executor thread. The mutex serialises store access, and a poisoned
//! lock is reported as a store error rather than propagated as a panic.
//!
//! Layout (single file DB, one row per event record and per checkpoint save):
//!
//! * `events(run_id, seq, payload)` — `payload` is the serialised
//!   [`EventRecord`], primary key `(run_id, seq)` keeps appends idempotent-safe.
//! * `checkpoints(run_id, seq, state, messages)` — latest checkpoint per run.
//! * `checkpoint_history(run_id, seq, state, messages)` — every save appended,
//!   ordered by SQLite `rowid` (insertion order).

use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use rusqlite::{Connection, OptionalExtension, params};
use zf_core::{EventRecord, Message, Result, RunId, ZfError};

use crate::checkpoint::{Checkpoint, CheckpointState, CheckpointStore};
use crate::eventlog::EventLog;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS events (
    run_id  TEXT    NOT NULL,
    seq     INTEGER NOT NULL,
    payload TEXT    NOT NULL,
    PRIMARY KEY (run_id, seq)
);
CREATE TABLE IF NOT EXISTS checkpoints (
    run_id   TEXT    PRIMARY KEY,
    seq      INTEGER NOT NULL,
    state    TEXT    NOT NULL,
    messages TEXT    NOT NULL
);
CREATE TABLE IF NOT EXISTS checkpoint_history (
    run_id   TEXT    NOT NULL,
    seq      INTEGER NOT NULL,
    state    TEXT    NOT NULL,
    messages TEXT    NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_checkpoint_history_run
    ON checkpoint_history (run_id, seq);
";

/// SQLite implementation of both [`EventLog`] and [`CheckpointStore`].
pub struct SqliteStore {
    conn: Arc<Mutex<Connection>>,
}

impl SqliteStore {
    /// Opens (creating if needed) the database file at `path`.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path).map_err(sqlite_err)?;
        configure_connection(&conn)?;
        Self::from_connection(conn)
    }

    /// Opens a throw-away in-memory database (useful for tests).
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().map_err(sqlite_err)?;
        Self::from_connection(conn)
    }

    fn from_connection(conn: Connection) -> Result<Self> {
        conn.execute_batch(SCHEMA).map_err(sqlite_err)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// Runs `operation` against the shared connection on Tokio's blocking
    /// pool, so synchronous SQLite I/O never stalls an async executor thread.
    async fn with_connection<T, F>(&self, operation: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    {
        let conn = Arc::clone(&self.conn);
        tokio::task::spawn_blocking(move || {
            let mut conn = conn
                .lock()
                .map_err(|_| ZfError::Store("sqlite connection lock poisoned".into()))?;
            operation(&mut conn)
        })
        .await
        .map_err(|error| ZfError::Store(format!("sqlite blocking task failed: {error}")))?
    }

    /// Returns the latest checkpoint of every run that has ever saved one,
    /// most recently persisted run first.
    ///
    /// Ordering is by the `rowid` of each run's latest `checkpoint_history`
    /// row: an upsert into `checkpoints` keeps the original rowid for an
    /// existing run, so the history table is the reliable recency clock.
    pub async fn list_checkpoints(&self) -> Result<Vec<Checkpoint>> {
        self.with_connection(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT c.run_id, c.seq, c.state, c.messages FROM checkpoints c \
                     JOIN (SELECT run_id, MAX(rowid) AS last_rowid FROM checkpoint_history \
                           GROUP BY run_id) latest \
                       ON latest.run_id = c.run_id \
                     ORDER BY latest.last_rowid DESC",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                })
                .map_err(sqlite_err)?;
            let mut checkpoints = Vec::new();
            for row in rows {
                let (run_id, seq, state, messages) = row.map_err(sqlite_err)?;
                checkpoints.push(decode_checkpoint(&RunId(run_id), seq, &state, &messages)?);
            }
            Ok(checkpoints)
        })
        .await
    }

    /// Returns every checkpoint ever saved for `run_id`, in save order.
    pub async fn load_history(&self, run_id: &RunId) -> Result<Vec<Checkpoint>> {
        let run_id = run_id.clone();
        self.with_connection(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT seq, state, messages FROM checkpoint_history \
                     WHERE run_id = ?1 ORDER BY rowid ASC",
                )
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![run_id.0], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })
                .map_err(sqlite_err)?;
            let mut checkpoints = Vec::new();
            for row in rows {
                let (seq, state, messages) = row.map_err(sqlite_err)?;
                checkpoints.push(decode_checkpoint(&run_id, seq, &state, &messages)?);
            }
            Ok(checkpoints)
        })
        .await
    }

    /// Appends `records` for `run_id` inside a single transaction.
    ///
    /// One `COMMIT` for a batch is dramatically cheaper than one per record,
    /// and the cached insert statement stays prepared across every row.
    pub async fn append_batch(&self, run_id: &RunId, records: &[EventRecord]) -> Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        let run_id = run_id.clone();
        let records = records.to_vec();
        self.with_connection(move |conn| {
            let tx = conn.transaction().map_err(sqlite_err)?;
            {
                let mut stmt = tx
                    .prepare_cached("INSERT INTO events (run_id, seq, payload) VALUES (?1, ?2, ?3)")
                    .map_err(sqlite_err)?;
                for record in &records {
                    let payload = serde_json::to_string(record)?;
                    stmt.execute(params![run_id.0, seq_to_i64(record.seq)?, payload])
                        .map_err(sqlite_err)?;
                }
            }
            tx.commit().map_err(sqlite_err)?;
            Ok(())
        })
        .await
    }

    /// Returns the most recent checkpoints saved with `seq` for `run_id`.
    pub async fn load_at(&self, run_id: &RunId, seq: u64) -> Result<Option<Checkpoint>> {
        let run_id = run_id.clone();
        self.with_connection(move |conn| {
            let seq = seq_to_i64(seq)?;
            let mut stmt = conn
                .prepare_cached(
                    "SELECT seq, state, messages FROM checkpoint_history \
                     WHERE run_id = ?1 AND seq = ?2 ORDER BY rowid DESC LIMIT 1",
                )
                .map_err(sqlite_err)?;
            let row = stmt
                .query_row(params![run_id.0, seq], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })
                .optional()
                .map_err(sqlite_err)?;
            row.map(|(seq, state, messages)| decode_checkpoint(&run_id, seq, &state, &messages))
                .transpose()
        })
        .await
    }

    /// Seeds `run_id` with a fresh `Created` checkpoint at `seq`, carrying
    /// `messages`, so a runner can continue the conversation from there.
    ///
    /// This is the write side of rewinding to a historical state: it records a
    /// checkpoint a normal run would not have produced (a restored conversation
    /// at an arbitrary sequence) that the run loop then extends.
    pub async fn seed_restored(
        &self,
        run_id: &RunId,
        seq: u64,
        messages: Vec<Message>,
    ) -> Result<()> {
        let checkpoint = Checkpoint {
            run_id: run_id.clone(),
            seq,
            state: CheckpointState::Created,
            messages,
        };
        CheckpointStore::save(self, &checkpoint).await
    }
}

#[async_trait]
impl EventLog for SqliteStore {
    async fn append(&self, run_id: &RunId, record: &EventRecord) -> Result<()> {
        let run_id = run_id.clone();
        let record = record.clone();
        self.with_connection(move |conn| {
            let seq = seq_to_i64(record.seq)?;
            let payload = serde_json::to_string(&record)?;
            let mut stmt = conn
                .prepare_cached("INSERT INTO events (run_id, seq, payload) VALUES (?1, ?2, ?3)")
                .map_err(sqlite_err)?;
            stmt.execute(params![run_id.0, seq, payload])
                .map_err(sqlite_err)?;
            Ok(())
        })
        .await
    }

    async fn read_all(&self, run_id: &RunId) -> Result<Vec<EventRecord>> {
        let run_id = run_id.clone();
        self.with_connection(move |conn| {
            let mut stmt = conn
                .prepare_cached("SELECT payload FROM events WHERE run_id = ?1 ORDER BY seq ASC")
                .map_err(sqlite_err)?;
            let rows = stmt
                .query_map(params![run_id.0], |row| row.get::<_, String>(0))
                .map_err(sqlite_err)?;
            let mut records = Vec::new();
            for row in rows {
                let payload = row.map_err(sqlite_err)?;
                let record = serde_json::from_str(&payload).map_err(|error| {
                    ZfError::Store(format!("events payload for run {}: {error}", run_id.0))
                })?;
                records.push(record);
            }
            Ok(records)
        })
        .await
    }
}

#[async_trait]
impl CheckpointStore for SqliteStore {
    async fn save(&self, checkpoint: &Checkpoint) -> Result<()> {
        let checkpoint = checkpoint.clone();
        self.with_connection(move |conn| {
            let seq = seq_to_i64(checkpoint.seq)?;
            let state = encode_state(checkpoint.state)?;
            let messages = serde_json::to_string(&checkpoint.messages)?;

            let tx = conn.transaction().map_err(sqlite_err)?;
            {
                let mut upsert = tx
                    .prepare_cached(
                        "INSERT INTO checkpoints (run_id, seq, state, messages) \
                         VALUES (?1, ?2, ?3, ?4) \
                         ON CONFLICT(run_id) DO UPDATE SET \
                             seq = excluded.seq, \
                             state = excluded.state, \
                             messages = excluded.messages",
                    )
                    .map_err(sqlite_err)?;
                upsert
                    .execute(params![checkpoint.run_id.0, seq, state, messages])
                    .map_err(sqlite_err)?;
            }
            {
                let mut history = tx
                    .prepare_cached(
                        "INSERT INTO checkpoint_history (run_id, seq, state, messages) \
                         VALUES (?1, ?2, ?3, ?4)",
                    )
                    .map_err(sqlite_err)?;
                history
                    .execute(params![checkpoint.run_id.0, seq, state, messages])
                    .map_err(sqlite_err)?;
            }
            tx.commit().map_err(sqlite_err)?;
            Ok(())
        })
        .await
    }

    async fn load(&self, run_id: &RunId) -> Result<Option<Checkpoint>> {
        let run_id = run_id.clone();
        self.with_connection(move |conn| {
            let row = load_checkpoint_row(conn, &run_id.0)?;
            row.map(|(seq, state, messages)| decode_checkpoint(&run_id, seq, &state, &messages))
                .transpose()
        })
        .await
    }

    async fn list(&self) -> Result<Vec<Checkpoint>> {
        self.list_checkpoints().await
    }

    async fn delete_run(&self, run_id: &RunId) -> Result<bool> {
        let run_id = run_id.clone();
        self.with_connection(move |conn| {
            let tx = conn.transaction().map_err(sqlite_err)?;
            let mut removed = 0usize;
            for table in ["checkpoint_history", "checkpoints"] {
                let statement = format!("DELETE FROM {table} WHERE run_id = ?1");
                removed += tx
                    .execute(&statement, params![run_id.0])
                    .map_err(sqlite_err)?;
            }
            tx.commit().map_err(sqlite_err)?;
            Ok(removed > 0)
        })
        .await
    }
}

/// Reads the latest checkpoint row for `run_id` via a cached statement.
fn load_checkpoint_row(
    conn: &mut Connection,
    run_id: &str,
) -> Result<Option<(i64, String, String)>> {
    let mut stmt = conn
        .prepare_cached("SELECT seq, state, messages FROM checkpoints WHERE run_id = ?1")
        .map_err(sqlite_err)?;
    stmt.query_row(params![run_id], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))
    })
    .optional()
    .map_err(sqlite_err)
}

fn sqlite_err(error: rusqlite::Error) -> ZfError {
    ZfError::Store(format!("sqlite: {error}"))
}

/// Applies the pragmas used by file-backed databases.
///
/// `PRAGMA journal_mode = WAL` returns the journal mode actually in effect,
/// which is asserted to be `wal` so a silently degraded filesystem (for
/// example one that cannot support WAL) fails loudly at open time instead of
/// at the first concurrent write.
fn configure_connection(conn: &Connection) -> Result<()> {
    let journal_mode: String = conn
        .query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))
        .map_err(sqlite_err)?;
    if journal_mode != "wal" {
        return Err(ZfError::Store(format!(
            "sqlite journal_mode is {journal_mode:?}, expected \"wal\""
        )));
    }
    conn.execute_batch("PRAGMA synchronous = NORMAL; PRAGMA busy_timeout = 5000;")
        .map_err(sqlite_err)?;
    Ok(())
}

fn seq_to_i64(seq: u64) -> Result<i64> {
    i64::try_from(seq)
        .map_err(|_| ZfError::Store(format!("seq {seq} does not fit in SQLite INTEGER")))
}

fn seq_from_i64(seq: i64) -> u64 {
    seq as u64
}

fn encode_state(state: CheckpointState) -> Result<String> {
    Ok(serde_json::to_value(state)?
        .as_str()
        .ok_or_else(|| ZfError::Store("checkpoint state did not serialise as a string".into()))?
        .to_string())
}

fn decode_state(raw: &str) -> Result<CheckpointState> {
    serde_json::from_value(serde_json::Value::String(raw.to_string()))
        .map_err(|error| ZfError::Store(format!("invalid checkpoint state {raw:?}: {error}")))
}

fn decode_checkpoint(run_id: &RunId, seq: i64, state: &str, messages: &str) -> Result<Checkpoint> {
    let messages: Vec<Message> = serde_json::from_str(messages).map_err(|error| {
        ZfError::Store(format!("checkpoint messages for run {}: {error}", run_id.0))
    })?;
    Ok(Checkpoint {
        run_id: run_id.clone(),
        seq: seq_from_i64(seq),
        state: decode_state(state)?,
        messages,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use zf_core::{Event, RunId};

    fn sample_checkpoint(run_id: &RunId, seq: u64, state: CheckpointState) -> Checkpoint {
        Checkpoint {
            run_id: run_id.clone(),
            seq,
            state,
            messages: vec![Message::user("hi"), Message::assistant("hello")],
        }
    }

    #[tokio::test]
    async fn events_roundtrip_in_seq_order() {
        let store = SqliteStore::open_in_memory().unwrap();
        let run_id = RunId::new();
        for seq in 0..3u64 {
            store
                .append(
                    &run_id,
                    &EventRecord::new(
                        seq,
                        Event::RunCompleted {
                            content: format!("done-{seq}"),
                        },
                    ),
                )
                .await
                .unwrap();
        }

        let events = store.read_all(&run_id).await.unwrap();
        assert_eq!(
            events.iter().map(|e| e.seq).collect::<Vec<_>>(),
            vec![0, 1, 2]
        );
        assert_eq!(events[2].event.type_name(), "run_completed");

        assert!(store.read_all(&RunId::new()).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn save_keeps_latest_and_appends_history() {
        let store = SqliteStore::open_in_memory().unwrap();
        let run_id = RunId::new();
        let created = sample_checkpoint(&run_id, 0, CheckpointState::Created);
        let completed = sample_checkpoint(&run_id, 7, CheckpointState::Completed);

        store.save(&created).await.unwrap();
        store.save(&completed).await.unwrap();
        // Re-saving the same seq is the "latest wins, history keeps both" case.
        let retried = sample_checkpoint(&run_id, 7, CheckpointState::ToolTurn);
        store.save(&retried).await.unwrap();

        assert_eq!(store.load(&run_id).await.unwrap(), Some(retried.clone()));

        let history = store.load_history(&run_id).await.unwrap();
        assert_eq!(history.len(), 3);
        assert_eq!(history[0], created);
        assert_eq!(history[1], completed);
        assert_eq!(history[2], retried);

        assert_eq!(store.load_at(&run_id, 7).await.unwrap(), Some(retried));
        assert_eq!(store.load_at(&run_id, 0).await.unwrap(), Some(created));
        assert_eq!(store.load_at(&run_id, 99).await.unwrap(), None);
        assert_eq!(store.load(&RunId::new()).await.unwrap(), None);
        assert!(store.load_history(&RunId::new()).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn append_batch_writes_all_rows_in_one_commit() {
        let store = SqliteStore::open_in_memory().unwrap();
        let run_id = RunId::new();
        let batch: Vec<EventRecord> = (0..5u64)
            .map(|seq| {
                EventRecord::new(
                    seq,
                    Event::RunCompleted {
                        content: format!("done-{seq}"),
                    },
                )
            })
            .collect();
        store.append_batch(&run_id, &batch).await.unwrap();

        let events = store.read_all(&run_id).await.unwrap();
        assert_eq!(
            events.iter().map(|e| e.seq).collect::<Vec<_>>(),
            vec![0, 1, 2, 3, 4]
        );
        // An empty batch is a no-op.
        store.append_batch(&run_id, &[]).await.unwrap();
        assert_eq!(store.read_all(&run_id).await.unwrap().len(), 5);
    }

    #[tokio::test]
    async fn list_checkpoints_returns_latest_per_run_newest_first() {
        let store = SqliteStore::open_in_memory().unwrap();
        assert!(store.list_checkpoints().await.unwrap().is_empty());

        let first = RunId::new();
        let second = RunId::new();
        let third = RunId::new();

        store
            .save(&sample_checkpoint(&first, 1, CheckpointState::Created))
            .await
            .unwrap();
        store
            .save(&sample_checkpoint(&second, 1, CheckpointState::Created))
            .await
            .unwrap();
        // A newer save of `first` bumps its rowid to the most recent position.
        let latest_first = sample_checkpoint(&first, 9, CheckpointState::Completed);
        store.save(&latest_first).await.unwrap();
        store
            .save(&sample_checkpoint(&third, 2, CheckpointState::ToolTurn))
            .await
            .unwrap();

        let listed = store.list_checkpoints().await.unwrap();
        assert_eq!(
            listed.iter().map(|c| c.run_id.clone()).collect::<Vec<_>>(),
            vec![third.clone(), first.clone(), second.clone()]
        );
        assert_eq!(listed[1], latest_first, "only the latest checkpoint wins");
        // The trait method reports the same listing.
        let via_trait = CheckpointStore::list(&store).await.unwrap();
        assert_eq!(via_trait, listed);
    }

    #[tokio::test]
    async fn reopens_persisted_file() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("nested/zenforge.db");
        let run_id = RunId::new();
        let checkpoint = sample_checkpoint(&run_id, 4, CheckpointState::ToolTurn);
        {
            let store = SqliteStore::open(&db).unwrap();
            store
                .append(
                    &run_id,
                    &EventRecord::new(0, Event::RunFailed { error: "x".into() }),
                )
                .await
                .unwrap();
            store.save(&checkpoint).await.unwrap();
        }
        let store = SqliteStore::open(&db).unwrap();
        assert_eq!(store.load(&run_id).await.unwrap(), Some(checkpoint.clone()));
        assert_eq!(store.load_history(&run_id).await.unwrap(), vec![checkpoint]);
        assert_eq!(store.read_all(&run_id).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn delete_run_removes_all_checkpoints_and_history() {
        let store = SqliteStore::open_in_memory().unwrap();
        let kept = RunId::new();
        let removed = RunId::new();

        for run_id in [&kept, &removed] {
            store
                .save(&sample_checkpoint(run_id, 0, CheckpointState::Created))
                .await
                .unwrap();
            store
                .save(&sample_checkpoint(run_id, 3, CheckpointState::Completed))
                .await
                .unwrap();
        }

        assert!(store.delete_run(&removed).await.unwrap());
        assert_eq!(store.load(&removed).await.unwrap(), None);
        assert!(store.load_history(&removed).await.unwrap().is_empty());

        assert_eq!(store.load(&kept).await.unwrap().unwrap().seq, 3);
        assert_eq!(store.load_history(&kept).await.unwrap().len(), 2);

        // The run row disappears from listings and a second delete is a no-op.
        let listed: Vec<RunId> = store
            .list_checkpoints()
            .await
            .unwrap()
            .into_iter()
            .map(|checkpoint| checkpoint.run_id)
            .collect();
        assert_eq!(listed, vec![kept]);
        assert!(!store.delete_run(&removed).await.unwrap());
    }
}
