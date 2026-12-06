use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::{
    cell::Cell,
    fs, io,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use crate::config::{DATABASE, Result};

const VERSION: i64 = 1;
const DAY_MS: i64 = 86_400_000;
const SCHEMA: &str = "
CREATE TABLE clips (
    id INTEGER PRIMARY KEY,
    content TEXT NOT NULL,
    hash BLOB NOT NULL UNIQUE CHECK(length(hash) = 32),
    source_app TEXT NOT NULL,
    char_count INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    last_used_at INTEGER NOT NULL,
    copy_count INTEGER NOT NULL DEFAULT 1,
    favorite INTEGER NOT NULL DEFAULT 0 CHECK(favorite IN (0,1)),
    pinned INTEGER NOT NULL DEFAULT 0 CHECK(pinned IN (0,1)),
    pinned_at INTEGER
);
CREATE INDEX clips_order ON clips (pinned DESC, last_used_at DESC, id DESC);
CREATE INDEX clips_favorite ON clips (favorite);
PRAGMA user_version = 1;";

pub struct Database {
    conn: Connection,
    last_write: Cell<i64>,
}

#[derive(Debug)]
pub struct Clip {
    pub id: i64,
    pub content: String,
    pub char_count: i64,
    pub created_at: i64,
    pub last_used_at: i64,
    pub copy_count: i64,
    pub favorite: bool,
    pub pinned: bool,
    pub pinned_at: Option<i64>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Filter {
    #[default]
    All,
    Favorites,
    Pinned,
}

impl Database {
    pub fn open(dir: &Path) -> Result<Self> {
        fs::create_dir_all(dir)?;
        let mut conn = Connection::open(dir.join(DATABASE))?;
        conn.busy_timeout(Duration::from_secs(2))?;
        let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version > VERSION {
            return Err(io::Error::other(format!(
                "Database schema version {version} is newer than {VERSION}"
            ))
            .into());
        }
        let mode: String = conn.query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))?;
        if !mode.eq_ignore_ascii_case("wal") {
            return Err(io::Error::other(format!("SQLite could not enable WAL: {mode}")).into());
        }
        if version == 0 {
            let tx = conn.transaction()?;
            tx.execute_batch(SCHEMA)?;
            tx.commit()?;
        }
        let last_write = conn.query_row(
            "SELECT coalesce(max(last_used_at), 0) FROM clips",
            [],
            |row| row.get(0),
        )?;
        Ok(Self {
            conn,
            last_write: Cell::new(last_write),
        })
    }

    fn next_timestamp(&self) -> i64 {
        let stamp = now_ms().max(self.last_write.get().saturating_add(1));
        self.last_write.set(stamp);
        stamp
    }

    pub fn capture(&self, content: &str, source_app: &str) -> Result<i64> {
        let hash = Sha256::digest(content.as_bytes());
        let id = self.conn.query_row(
            "INSERT INTO clips(content,hash,source_app,char_count,created_at,last_used_at)
             VALUES (?1,?2,?3,?4,?5,?5)
             ON CONFLICT(hash) DO UPDATE SET last_used_at=excluded.last_used_at,copy_count=clips.copy_count+1
             RETURNING id",
            params![content, &hash[..], source_app, content.chars().count() as i64, self.next_timestamp()],
            |row| row.get(0),
        )?;
        Ok(id)
    }

    pub fn data_version(&self) -> Result<i64> {
        Ok(self
            .conn
            .pragma_query_value(None, "data_version", |r| r.get(0))?)
    }

    pub fn search_previews(&self, query: &str, filter: Filter) -> Result<Vec<Clip>> {
        self.search_with_projection(query, filter, "substr(content,1,280)")
    }

    pub fn search(&self, query: &str, filter: Filter) -> Result<Vec<Clip>> {
        self.search_with_projection(query, filter, "content")
    }

    fn search_with_projection(
        &self,
        query: &str,
        filter: Filter,
        projection: &str,
    ) -> Result<Vec<Clip>> {
        let pattern = format!(
            "%{}%",
            query
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_")
        );
        let predicate = match filter {
            Filter::All => "",
            Filter::Favorites => " AND favorite=1",
            Filter::Pinned => " AND pinned=1",
        };
        let sql = format!(
            "SELECT id,{projection},char_count,created_at,last_used_at,copy_count,favorite,pinned,pinned_at
             FROM clips WHERE (?1 IS NULL OR content LIKE ?1 ESCAPE '\\'){predicate}
             ORDER BY pinned DESC,last_used_at DESC,id DESC"
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let pattern = (!query.is_empty()).then_some(pattern);
        let clips = stmt.query_map([pattern], |row| {
            Ok(Clip {
                id: row.get(0)?,
                content: row.get(1)?,
                char_count: row.get(2)?,
                created_at: row.get(3)?,
                last_used_at: row.get(4)?,
                copy_count: row.get(5)?,
                favorite: row.get(6)?,
                pinned: row.get(7)?,
                pinned_at: row.get(8)?,
            })
        })?;
        Ok(clips.collect::<rusqlite::Result<_>>()?)
    }

    pub fn set_favorite(&self, id: i64, favorite: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE clips SET favorite=?2 WHERE id=?1",
            params![id, favorite],
        )?;
        Ok(())
    }

    pub fn set_pinned(&self, id: i64, pinned: bool) -> Result<()> {
        let stamp = pinned.then(|| self.next_timestamp());
        self.conn.execute(
            "UPDATE clips SET pinned=?2,pinned_at=?3 WHERE id=?1",
            params![id, pinned, stamp],
        )?;
        Ok(())
    }

    pub fn delete(&self, id: i64) -> Result<()> {
        self.conn.execute("DELETE FROM clips WHERE id=?1", [id])?;
        Ok(())
    }

    pub fn touch(&self, id: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE clips SET last_used_at=?2 WHERE id=?1",
            params![id, self.next_timestamp()],
        )?;
        Ok(())
    }

    pub fn content(&self, id: i64) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT content FROM clips WHERE id=?1", [id], |row| {
                row.get(0)
            })
            .optional()?)
    }

    pub fn cleanup(&mut self, retention_days: i64, max_items: i64) -> Result<usize> {
        self.cleanup_at(now_ms(), retention_days, max_items)
    }

    fn cleanup_at(&mut self, now: i64, retention_days: i64, max_items: i64) -> Result<usize> {
        let tx = self.conn.transaction()?;
        let old = tx.execute(
            "DELETE FROM clips WHERE favorite=0 AND pinned=0 AND last_used_at < ?1",
            [now.saturating_sub(retention_days.saturating_mul(DAY_MS))],
        )?;
        let over = tx.execute(
            "DELETE FROM clips WHERE id IN (
                SELECT id FROM clips WHERE favorite=0 AND pinned=0 ORDER BY last_used_at DESC,id DESC
                LIMIT -1 OFFSET max(0, ?1-(SELECT count(*) FROM clips WHERE favorite=1 OR pinned=1))
            )", [max_items],
        )?;
        tx.commit()?;
        Ok(old + over)
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

pub struct CleanupWorker {
    stop: std::sync::mpsc::Sender<()>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl CleanupWorker {
    pub fn start(dir: std::path::PathBuf, retention_days: i64, max_items: i64) -> io::Result<Self> {
        Self::start_with_interval(dir, retention_days, max_items, Duration::from_secs(3600))
    }

    fn start_with_interval(
        dir: std::path::PathBuf,
        retention_days: i64,
        max_items: i64,
        interval: Duration,
    ) -> io::Result<Self> {
        use std::sync::mpsc::{self, RecvTimeoutError};
        let (stop, signal) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("cliprust-cleanup".into())
            .spawn(move || {
                while signal.recv_timeout(interval) == Err(RecvTimeoutError::Timeout) {
                    match Database::open(&dir)
                        .and_then(|mut db| db.cleanup(retention_days, max_items))
                    {
                        Ok(removed) => {
                            tracing::info!(removed, "scheduled database cleanup finished")
                        }
                        Err(error) => tracing::error!(%error, "scheduled database cleanup failed"),
                    }
                }
            })?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for CleanupWorker {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn fixture() -> (tempfile::TempDir, Database) {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        (dir, db)
    }

    #[test]
    fn insertion_wal_schema_and_restart() {
        let (dir, db) = fixture();
        let id = db.capture("中文😀\r\n原文 ", "test.exe").unwrap();
        assert_eq!(
            db.conn
                .pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            db.conn
                .pragma_query_value(None, "journal_mode", |r| r.get::<_, String>(0))
                .unwrap(),
            "wal"
        );
        assert_eq!(
            db.conn
                .query_row("SELECT length(hash) FROM clips", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            32
        );
        drop(db);
        let db = Database::open(dir.path()).unwrap();
        let clips = db.search("", Filter::All).unwrap();
        let c = &clips[0];
        assert_eq!(c.id, id);
        assert_eq!(c.content, "中文😀\r\n原文 ");
        assert_eq!(c.char_count, 8);
        assert_eq!(
            db.conn
                .query_row("SELECT source_app FROM clips WHERE id=?1", [id], |row| {
                    row.get::<_, String>(0)
                })
                .unwrap(),
            "test.exe"
        );
        assert_eq!(c.copy_count, 1);
        assert_eq!(c.created_at, c.last_used_at);
    }

    #[test]
    fn duplicate_moves_to_front_and_keeps_marks() {
        let (_dir, db) = fixture();
        let id = db.capture("duplicate", "first").unwrap();
        db.set_favorite(id, true).unwrap();
        db.capture("another", "second").unwrap();
        assert_eq!(db.capture("duplicate", "third").unwrap(), id);
        let rows = db.search("", Filter::All).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, id);
        assert_eq!(rows[0].copy_count, 2);
        assert!(rows[0].favorite);
        assert!(rows[0].last_used_at > rows[0].created_at);
    }

    #[test]
    fn literal_search_and_filters() {
        let (_dir, db) = fixture();
        let id = db.capture("100%_Alpha\\ 中文 😀", "test").unwrap();
        let next = db.capture("100xxALPHA 中文 🤔", "test").unwrap();
        for (query, count) in [
            ("%_aLpHa", 1),
            ("\\", 1),
            ("中文", 2),
            ("😀", 1),
            ("' OR 1=1", 0),
        ] {
            assert_eq!(db.search(query, Filter::All).unwrap().len(), count);
        }
        db.set_favorite(id, true).unwrap();
        db.set_pinned(id, true).unwrap();
        let all = db.search("", Filter::All).unwrap();
        assert_eq!(all[0].id, id);
        assert!(all[0].pinned && all[0].pinned_at.is_some());
        assert_eq!(db.search("", Filter::Favorites).unwrap()[0].id, id);
        assert_eq!(db.search("", Filter::Pinned).unwrap()[0].id, id);
        db.set_pinned(id, false).unwrap();
        assert!(db.search("", Filter::Pinned).unwrap().is_empty());
        assert_eq!(db.content(id).unwrap().unwrap(), "100%_Alpha\\ 中文 😀");
        db.touch(id).unwrap();
        assert_eq!(db.search("", Filter::All).unwrap()[0].copy_count, 1);
        db.delete(next).unwrap();
        assert!(db.content(next).unwrap().is_none());
    }

    #[test]
    fn cleanup_preserves_favorites_and_pins_even_over_limit() {
        let (_dir, mut db) = fixture();
        let fav = db.capture("favorite", "").unwrap();
        let pin = db.capture("pinned", "").unwrap();
        let expired = db.capture("expired", "").unwrap();
        let extra = db.capture("extra", "").unwrap();
        let latest = db.capture("latest", "").unwrap();
        db.set_favorite(fav, true).unwrap();
        db.set_pinned(pin, true).unwrap();
        let now = now_ms();
        db.conn
            .execute(
                "UPDATE clips SET last_used_at=?1 WHERE id IN (?2,?3,?4)",
                params![now - 10 * DAY_MS, fav, pin, expired],
            )
            .unwrap();
        assert_eq!(db.cleanup_at(now, 5, 3).unwrap(), 2);
        assert!(db.content(expired).unwrap().is_none() && db.content(extra).unwrap().is_none());
        assert!(db.content(latest).unwrap().is_some());
        assert_eq!(db.cleanup_at(now, 5, 1).unwrap(), 1);
        assert_eq!(db.search("", Filter::All).unwrap().len(), 2);
        assert!(db.content(fav).unwrap().is_some() && db.content(pin).unwrap().is_some());
    }

    #[test]
    fn scheduled_cleanup_runs_without_window_repaint() {
        let (dir, db) = fixture();
        let id = db.capture("expired clip", "").unwrap();
        db.conn
            .execute("UPDATE clips SET last_used_at=0 WHERE id=?1", [id])
            .unwrap();
        let _worker = CleanupWorker::start_with_interval(
            dir.path().to_path_buf(),
            1,
            100,
            Duration::from_millis(20),
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while db.content(id).unwrap().is_some() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(db.content(id).unwrap().is_none());
    }

    #[test]
    fn search_10000_rows_under_50ms() {
        let (_dir, mut db) = fixture();
        let tx = db.conn.transaction().unwrap();
        {
            let mut stmt=tx.prepare("INSERT INTO clips(content,hash,source_app,char_count,created_at,last_used_at) VALUES (?1,?2,'bench',40,?3,?3)").unwrap();
            for i in 0..10_000 {
                let text = format!(
                    "文本与 emoji 😀 / item {i:05} / {}",
                    if i % 20 == 0 { "needle%_" } else { "other" }
                );
                let hash = Sha256::digest(text.as_bytes());
                stmt.execute(params![text, &hash[..], i]).unwrap();
            }
        }
        tx.commit().unwrap();
        let start = Instant::now();
        let hits = db.search("needle%_", Filter::All).unwrap();
        let elapsed = start.elapsed();
        eprintln!(
            "SQLite search: 10000 records, {} results, {:.3} ms",
            hits.len(),
            elapsed.as_secs_f64() * 1000.0
        );
        assert_eq!(hits.len(), 500);
        assert!(
            elapsed < Duration::from_millis(50),
            "search took {elapsed:?}"
        );
    }
}
