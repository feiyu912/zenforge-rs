//! Persistent local cache backed by SQLite (WAL mode) at
//! `<data-dir>/web-cache.db`.
//!
//! Two tables: `search_cache` (TTL 15 minutes) and `fetch_cache` (TTL 60
//! minutes). Every entry stores a JSON payload plus an expiry timestamp in
//! Unix milliseconds, so expiry is explicit and independent of clock skew in
//! tests (an injectable clock hook lets tests advance time).

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};
use zf_core::{Result, ZfError};

/// File name of the cache database inside the data directory.
pub const CACHE_FILE: &str = "web-cache.db";
/// TTL for search results.
pub const SEARCH_TTL: Duration = Duration::from_secs(15 * 60);
/// TTL for fetched pages.
pub const FETCH_TTL: Duration = Duration::from_secs(60 * 60);

const SCHEMA: &str = "
PRAGMA journal_mode = WAL;
CREATE TABLE IF NOT EXISTS search_cache (
    key        TEXT    PRIMARY KEY,
    payload    TEXT    NOT NULL,
    expires_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS fetch_cache (
    key        TEXT    PRIMARY KEY,
    payload    TEXT    NOT NULL,
    expires_at INTEGER NOT NULL
);
";

fn sqlite_err(error: rusqlite::Error) -> ZfError {
    ZfError::Store(format!("web cache: {error}"))
}

fn system_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Persistent cache with injectable clock for tests.
pub struct WebCache {
    conn: Arc<Mutex<Connection>>,
    clock_override: Arc<AtomicU64>,
}

impl WebCache {
    /// Opens (creating if needed) `<data_dir>/web-cache.db`.
    pub fn open(data_dir: &Path) -> Result<Self> {
        let path = data_dir.join(CACHE_FILE);
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(&path).map_err(sqlite_err)?;
        conn.execute_batch(SCHEMA).map_err(sqlite_err)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            clock_override: Arc::new(AtomicU64::new(0)),
        })
    }

    /// In-memory cache for tests.
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().map_err(sqlite_err)?;
        conn.execute_batch(SCHEMA).map_err(sqlite_err)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            clock_override: Arc::new(AtomicU64::new(0)),
        })
    }

    /// Test hook: sets the cache clock to `ms` (0 restores real time).
    pub fn set_clock_ms(&self, ms: u64) {
        self.clock_override.store(ms, Ordering::Relaxed);
    }

    fn now_ms(&self) -> u64 {
        let manual = self.clock_override.load(Ordering::Relaxed);
        if manual != 0 { manual } else { system_millis() }
    }

    /// Looks up a cached JSON value from `table`, dropping expired rows.
    fn get(&self, table: &'static str, key: &str) -> Result<Option<String>> {
        let conn = self.conn.lock().unwrap_or_else(PoisonError::into_inner);
        let now = self.now_ms();
        let sql = format!("SELECT payload, expires_at FROM {table} WHERE key = ?1");
        let row: Option<(String, i64)> = conn
            .query_row(&sql, params![key], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()
            .map_err(sqlite_err)?;
        match row {
            Some((payload, expires_at)) if (expires_at as u64) > now => Ok(Some(payload)),
            Some(_) => {
                let del = format!("DELETE FROM {table} WHERE key = ?1");
                let _ = conn.execute(&del, params![key]);
                Ok(None)
            }
            None => Ok(None),
        }
    }

    fn put(&self, table: &'static str, key: &str, payload: &str, ttl: Duration) -> Result<()> {
        let conn = self.conn.lock().unwrap_or_else(PoisonError::into_inner);
        let expires_at = (self.now_ms() + ttl.as_millis() as u64) as i64;
        let sql = format!(
            "INSERT INTO {table} (key, payload, expires_at) VALUES (?1, ?2, ?3) \
             ON CONFLICT(key) DO UPDATE SET payload = excluded.payload, expires_at = excluded.expires_at"
        );
        conn.execute(&sql, params![key, payload, expires_at])
            .map_err(sqlite_err)?;
        Ok(())
    }

    /// Reads a cached search result.
    pub fn get_search(&self, key: &str) -> Result<Option<String>> {
        self.get("search_cache", key)
    }

    /// Stores a search result with the 15-minute TTL.
    pub fn put_search(&self, key: &str, payload: &str) -> Result<()> {
        self.put("search_cache", key, payload, SEARCH_TTL)
    }

    /// Reads a cached fetched page.
    pub fn get_fetch(&self, key: &str) -> Result<Option<String>> {
        self.get("fetch_cache", key)
    }

    /// Stores a fetched page with the 60-minute TTL.
    pub fn put_fetch(&self, key: &str, payload: &str) -> Result<()> {
        self.put("fetch_cache", key, payload, FETCH_TTL)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_cache_roundtrip_and_expiry() {
        let cache = WebCache::open_in_memory().unwrap();
        cache.set_clock_ms(1_000);
        assert!(cache.get_search("q").unwrap().is_none());
        cache.put_search("q", "payload").unwrap();
        assert_eq!(cache.get_search("q").unwrap().as_deref(), Some("payload"));
        // Just before TTL: still present.
        cache.set_clock_ms(1_000 + SEARCH_TTL.as_millis() as u64 - 1);
        assert!(cache.get_search("q").unwrap().is_some());
        // At/after TTL: expired and evicted.
        cache.set_clock_ms(1_000 + SEARCH_TTL.as_millis() as u64);
        assert!(cache.get_search("q").unwrap().is_none());
        // Evicted row stays gone.
        assert!(cache.get_search("q").unwrap().is_none());
    }

    #[test]
    fn fetch_cache_roundtrip_and_expiry() {
        let cache = WebCache::open_in_memory().unwrap();
        cache.set_clock_ms(5_000);
        cache.put_fetch("https://a.dev/", "markdown").unwrap();
        assert_eq!(
            cache.get_fetch("https://a.dev/").unwrap().as_deref(),
            Some("markdown")
        );
        cache.set_clock_ms(5_000 + FETCH_TTL.as_millis() as u64 + 1);
        assert!(cache.get_fetch("https://a.dev/").unwrap().is_none());
    }

    #[test]
    fn cache_is_persistent_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        {
            let cache = WebCache::open(dir.path()).unwrap();
            cache.set_clock_ms(10_000);
            cache.put_search("persisted", "yes").unwrap();
        }
        let reopened = WebCache::open(dir.path()).unwrap();
        reopened.set_clock_ms(10_000);
        assert_eq!(
            reopened.get_search("persisted").unwrap().as_deref(),
            Some("yes")
        );
        assert!(dir.path().join(CACHE_FILE).exists());
    }
}
