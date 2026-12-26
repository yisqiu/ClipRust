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
    selects: Cell<usize>,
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

pub const PAGE_SIZE: usize = 50;
const FAVORITE: u8 = 1;
const PINNED: u8 = 2;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RowLite {
    pub id: i64,
    pub last_used_at: i64,
    flags: u8,
    pub preview: Box<str>,
}

/// Descending in the same order as the SQLite clips_order index.
pub type Cursor = (bool, i64, i64);

impl RowLite {
    fn new(id: i64, last_used_at: i64, favorite: bool, pinned: bool, text: &str) -> Self {
        let mut preview = String::with_capacity(160);
        let mut pending_space = false;
        let mut length = 0;
        for ch in text.chars().take(400) {
            if ch.is_whitespace() {
                pending_space = length > 0;
                continue;
            }
            if pending_space {
                if length + 1 >= 160 {
                    break;
                }
                preview.push(' ');
                length += 1;
                pending_space = false;
            }
            preview.push(ch);
            length += 1;
            if length == 160 {
                break;
            }
        }
        if preview.is_empty() {
            preview.push('·');
        }
        Self {
            id,
            last_used_at,
            flags: (u8::from(favorite) * FAVORITE) | (u8::from(pinned) * PINNED),
            preview: preview.into_boxed_str(),
        }
    }

    pub fn favorite(&self) -> bool {
        self.flags & FAVORITE != 0
    }
    pub fn pinned(&self) -> bool {
        self.flags & PINNED != 0
    }
    pub fn set_favorite(&mut self, value: bool) {
        self.flags = (self.flags & !FAVORITE) | (u8::from(value) * FAVORITE);
    }
    pub fn set_pinned(&mut self, value: bool) {
        self.flags = (self.flags & !PINNED) | (u8::from(value) * PINNED);
    }
    pub fn cursor(&self) -> Cursor {
        (self.pinned(), self.last_used_at, self.id)
    }
}

pub struct CapturedRow {
    pub row: RowLite,
    pub inserted: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Filter {
    #[default]
    All,
    Favorites,
    Pinned,
}

impl Filter {
    fn predicate(self) -> &'static str {
        match self {
            Self::All => "",
            Self::Favorites => " AND favorite=1",
            Self::Pinned => " AND pinned=1",
        }
    }
}

fn search_pattern(query: &str) -> String {
    let mut pattern = String::with_capacity(query.len() + 2);
    pattern.push('%');
    for ch in query.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            pattern.push('\\');
        }
        pattern.push(ch);
    }
    pattern.push('%');
    pattern
}

// SQLite's default LIKE folds ASCII case only. Use a fast byte-level
// rejection of literal nonmatches before the definitive SQLite LIKE check.
pub(crate) fn contains_ascii_folded(text: &[u8], needle: &[u8]) -> bool {
    let Some((&first, rest)) = needle.split_first() else {
        return true;
    };
    if first.is_ascii_alphabetic() {
        memchr::memchr2_iter(first.to_ascii_lowercase(), first.to_ascii_uppercase(), text).any(
            |start| {
                text.get(start + 1..)
                    .and_then(|tail| tail.get(..rest.len()))
                    .is_some_and(|tail| tail.eq_ignore_ascii_case(rest))
            },
        )
    } else {
        memchr::memchr_iter(first, text).any(|start| {
            text.get(start + 1..)
                .and_then(|tail| tail.get(..rest.len()))
                .is_some_and(|tail| tail.eq_ignore_ascii_case(rest))
        })
    }
}

pub(crate) fn configure_connection(conn: &Connection) -> rusqlite::Result<()> {
    conn.busy_timeout(Duration::from_secs(2))?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "cache_size", -512)?;
    conn.pragma_update(None, "temp_store", "MEMORY")?;
    Ok(())
}

// Two top-of-index seeks, one per pin group. SQLite picks the stamp inside
// the write statement, so past/future wall-clock changes and separate writer
// connections cannot move a fresh clip behind an older one.
const NEXT_STAMP: &str = "max(:clock,
    coalesce((SELECT min(last_used_at,9223372036854775806)+1 FROM clips
              WHERE pinned=0 ORDER BY last_used_at DESC,id DESC LIMIT 1),0),
    coalesce((SELECT min(last_used_at,9223372036854775806)+1 FROM clips
              WHERE pinned=1 ORDER BY last_used_at DESC,id DESC LIMIT 1),0))";

impl Database {
    pub fn open(dir: &Path) -> Result<Self> {
        fs::create_dir_all(dir)?;
        let mut conn = Connection::open(dir.join(DATABASE))?;
        configure_connection(&conn)?;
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
        Ok(Self {
            conn,
            selects: Cell::new(0),
        })
    }

    pub fn open_read_only(dir: &Path) -> Result<Self> {
        let conn = Connection::open_with_flags(
            dir.join(DATABASE),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        configure_connection(&conn)?;
        // File-backed pages keep a sparse substring scan from copying every
        // SQLite page into the reader cache; cap the mapped address range.
        conn.pragma_update(None, "mmap_size", 128 * 1024 * 1024)?;
        conn.create_scalar_function(
            "clip_contains",
            2,
            rusqlite::functions::FunctionFlags::SQLITE_DETERMINISTIC,
            |context| {
                let text = context.get_raw(0).as_bytes()?;
                let needle = context.get_raw(1).as_bytes()?;
                Ok(contains_ascii_folded(text, needle))
            },
        )?;
        Ok(Self {
            conn,
            selects: Cell::new(0),
        })
    }

    pub fn capture(&self, content: &str, source_app: &str) -> Result<i64> {
        Ok(self.capture_metadata(content, source_app)?.0)
    }

    pub fn capture_row(&self, content: &str, source_app: &str) -> Result<CapturedRow> {
        let (id, last_used_at, favorite, pinned, inserted) =
            self.capture_metadata(content, source_app)?;
        Ok(CapturedRow {
            row: RowLite::new(id, last_used_at, favorite, pinned, content),
            inserted,
        })
    }

    fn capture_metadata(
        &self,
        content: &str,
        source_app: &str,
    ) -> Result<(i64, i64, bool, bool, bool)> {
        use std::sync::LazyLock;
        static SQL: LazyLock<String> = LazyLock::new(|| {
            format!(
            "WITH next(stamp) AS (SELECT {NEXT_STAMP})
             INSERT INTO clips(content,hash,source_app,char_count,created_at,last_used_at)
             SELECT :text,:hash,:source,:len,stamp,stamp FROM next WHERE 1
             ON CONFLICT(hash) DO UPDATE SET last_used_at=excluded.last_used_at,copy_count=clips.copy_count+1
             RETURNING id,last_used_at,favorite,pinned,copy_count=1"
        )
        });
        let hash = Sha256::digest(content.as_bytes());
        Ok(self.conn.prepare_cached(&SQL)?.query_row(
            rusqlite::named_params! {":text": content, ":hash": &hash[..],
            ":source": source_app, ":len": content.chars().count() as i64, ":clock": now_ms()},
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )?)
    }

    pub fn select_count(&self) -> usize {
        self.selects.get()
    }

    fn record_select(&self) {
        self.selects.set(self.selects.get().saturating_add(1));
    }
    pub fn count(&self) -> Result<usize> {
        self.record_select();
        Ok(self
            .conn
            .query_row("SELECT count(*) FROM clips", [], |row| row.get(0))?)
    }

    pub fn page(&self, query: &str, filter: Filter, after: Option<Cursor>) -> Result<Vec<RowLite>> {
        self.record_select();
        Self::query_page(&self.conn, query, filter, after, "")
    }

    pub fn background_page(
        &self,
        query: &str,
        filter: Filter,
        after: Option<Cursor>,
    ) -> Result<Vec<RowLite>> {
        if query.is_empty() || filter != Filter::All || after.is_some() {
            return self.page(query, filter, after);
        }
        // Dense results stop in the indexed head. A sparse first page instead
        // scans in table order for locality. Evaluate both in one snapshot.
        let snapshot = self.conn.unchecked_transaction()?;
        let head = Self::query_page(
            &snapshot,
            query,
            filter,
            None,
            " WHERE id IN (SELECT id FROM clips ORDER BY pinned DESC,last_used_at DESC,id DESC LIMIT 256)",
        )?;
        if head.len() == PAGE_SIZE {
            return Ok(head);
        }
        Self::query_page(&snapshot, query, filter, None, " NOT INDEXED")
    }

    fn query_page(
        conn: &Connection,
        query: &str,
        filter: Filter,
        after: Option<Cursor>,
        plan: &str,
    ) -> Result<Vec<RowLite>> {
        let mut sql =
            String::from("SELECT id,last_used_at,favorite,pinned,substr(content,1,400) FROM clips");
        if plan.starts_with(" WHERE") {
            sql.push_str(plan);
        } else {
            sql.push_str(plan);
            sql.push_str(" WHERE 1=1");
        }
        let fast_reject = plan == " NOT INDEXED" && !query.contains('\0');
        if fast_reject {
            sql.push_str(" AND clip_contains(content, ?6)");
        }
        let pattern = (!query.is_empty()).then(|| search_pattern(query));
        if pattern.is_some() {
            sql.push_str(r" AND content LIKE ?1 ESCAPE '\'");
        }
        sql.push_str(filter.predicate());
        if after.is_some() {
            sql.push_str(" AND (pinned,last_used_at,id) < (?2,?3,?4)");
        }
        sql.push_str(" ORDER BY pinned DESC,last_used_at DESC,id DESC LIMIT ?5");
        let (pinned, stamp, id) = after.unwrap_or_default();
        let mut statement = conn.prepare_cached(&sql)?;
        let render = |r: &rusqlite::Row<'_>| {
            let text = r.get_ref(4)?.as_str()?;
            Ok(RowLite::new(
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                text,
            ))
        };
        let result = if fast_reject {
            statement.query_map(
                params![pattern, pinned, stamp, id, PAGE_SIZE, query],
                render,
            )?
        } else {
            statement.query_map(params![pattern, pinned, stamp, id, PAGE_SIZE], render)?
        };
        Ok(result.collect::<rusqlite::Result<_>>()?)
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
        self.record_select();
        let pattern = search_pattern(query);
        let predicate = filter.predicate();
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
        use std::sync::LazyLock;
        static SQL: LazyLock<String> = LazyLock::new(|| {
            format!(
                "UPDATE clips SET pinned=:pin,pinned_at=CASE WHEN :pin THEN {NEXT_STAMP} END WHERE id=:id"
            )
        });
        self.conn
            .prepare_cached(&SQL)?
            .execute(rusqlite::named_params! {":pin": pinned, ":id": id, ":clock": now_ms()})?;
        Ok(())
    }

    pub fn delete(&self, id: i64) -> Result<bool> {
        Ok(self.conn.execute("DELETE FROM clips WHERE id=?1", [id])? != 0)
    }

    pub fn touch(&self, id: i64) -> Result<i64> {
        use std::sync::LazyLock;
        static SQL: LazyLock<String> = LazyLock::new(|| {
            format!(
                "UPDATE clips SET last_used_at={NEXT_STAMP} WHERE id=:id RETURNING last_used_at"
            )
        });
        Ok(self
            .conn
            .prepare_cached(&SQL)?
            .query_row(
                rusqlite::named_params! {":id": id, ":clock": now_ms()},
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or_else(now_ms))
    }

    pub fn content(&self, id: i64) -> Result<Option<String>> {
        self.record_select();
        Ok(self
            .conn
            .query_row("SELECT content FROM clips WHERE id=?1", [id], |row| {
                row.get(0)
            })
            .optional()?)
    }

    pub fn hover_content(&self, id: i64) -> Result<Option<String>> {
        self.record_select();
        Ok(self
            .conn
            .query_row(
                "SELECT substr(content,1,4096) FROM clips WHERE id=?1",
                [id],
                |row| row.get(0),
            )
            .optional()?)
    }

    #[cfg(test)]
    pub fn cleanup(&mut self, retention_days: i64, max_items: i64) -> Result<usize> {
        self.cleanup_at(now_ms(), retention_days, max_items)
    }

    #[cfg(test)]
    fn cleanup_at(&mut self, now: i64, retention_days: i64, max_items: i64) -> Result<usize> {
        Ok(self.cleanup_ids_at(now, retention_days, max_items)?.len())
    }

    fn cleanup_ids_at(
        &mut self,
        now: i64,
        retention_days: i64,
        max_items: i64,
    ) -> Result<Vec<i64>> {
        let tx = self.conn.transaction()?;
        let mut ids = if retention_days == 0 {
            Vec::new()
        } else {
            let mut stmt = tx.prepare("DELETE FROM clips WHERE favorite=0 AND pinned=0 AND last_used_at < ?1 RETURNING id")?;
            stmt.query_map(
                [now.saturating_sub(retention_days.saturating_mul(DAY_MS))],
                |r| r.get(0),
            )?
            .collect::<rusqlite::Result<Vec<i64>>>()?
        };
        {
            // Walk only the excess from the oldest end of clips_order. If
            // protected clips alone exceed the cap, all others are eligible.
            let mut stmt = tx.prepare(
                "DELETE FROM clips WHERE id IN (
                    SELECT id FROM clips WHERE favorite=0 AND pinned=0 ORDER BY last_used_at ASC,id ASC
                    LIMIT max(0, (SELECT count(*) FROM clips) - ?1)
                ) RETURNING id"
            )?;
            for id in stmt.query_map([max_items], |r| r.get::<_, i64>(0))? {
                ids.push(id?);
            }
        }
        tx.commit()?;
        Ok(ids)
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
    pub fn start(
        dir: std::path::PathBuf,
        retention_days: i64,
        max_items: i64,
        feed: crate::history::Feed,
        ctx: eframe::egui::Context,
    ) -> io::Result<Self> {
        Self::start_inner(
            dir,
            retention_days,
            max_items,
            Duration::from_secs(3600),
            Some((feed, ctx)),
        )
    }

    #[cfg(test)]
    fn start_with_interval(
        dir: std::path::PathBuf,
        retention_days: i64,
        max_items: i64,
        interval: Duration,
    ) -> io::Result<Self> {
        Self::start_inner(dir, retention_days, max_items, interval, None)
    }

    fn cleanup_once(
        dir: &Path,
        retention_days: i64,
        max_items: i64,
        notify: Option<&(crate::history::Feed, eframe::egui::Context)>,
    ) -> Result<usize> {
        // Scope the write guard to one attempt, including publication. An
        // error must never hold it through the worker's one-hour wait.
        let order = notify.map(|(feed, _)| feed.write_order());
        let ids = Database::open(dir)?.cleanup_ids_at(now_ms(), retention_days, max_items)?;
        let removed = ids.len();
        let repaint = notify.and_then(|(feed, ctx)| feed.removed(ids).then_some(ctx));
        drop(order);
        if let Some(ctx) = repaint {
            crate::instance::wake_ui(ctx);
        }
        Ok(removed)
    }

    fn start_inner(
        dir: std::path::PathBuf,
        retention_days: i64,
        max_items: i64,
        interval: Duration,
        notify: Option<(crate::history::Feed, eframe::egui::Context)>,
    ) -> io::Result<Self> {
        use std::sync::mpsc::{self, RecvTimeoutError};
        let (stop, signal) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("cliprust-cleanup".into())
            .spawn(move || {
                let mut first = true;
                loop {
                    match Self::cleanup_once(&dir, retention_days, max_items, notify.as_ref()) {
                        Ok(removed) => {
                            tracing::info!(removed, first, "background database cleanup finished");
                        }
                        Err(error) => {
                            tracing::error!(%error, first, "background database cleanup failed")
                        }
                    }
                    first = false;
                    if signal.recv_timeout(interval) != Err(RecvTimeoutError::Timeout) {
                        break;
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
    fn keyset_crosses_pinned_boundary_and_tied_timestamps_without_skipping() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        for i in 1..=138 {
            let id = db.capture(&format!("test %_ {i:03}"), "fixture").unwrap();
            db.conn
                .execute(
                    "UPDATE clips SET pinned=?2,last_used_at=42 WHERE id=?1",
                    params![id, i % 3 == 0],
                )
                .unwrap();
        }
        let expected: Vec<_> = db
            .search("", Filter::All)
            .unwrap()
            .into_iter()
            .map(|r| r.id)
            .collect();
        let first = db.page("%_", Filter::All, None).unwrap();
        assert_eq!(first.len(), PAGE_SIZE);
        assert!(first[45].pinned() && !first[46].pinned());
        let second = db
            .page("%_", Filter::All, first.last().map(RowLite::cursor))
            .unwrap();
        let third = db
            .page("%_", Filter::All, second.last().map(RowLite::cursor))
            .unwrap();
        assert_eq!((second.len(), third.len()), (50, 38));
        assert_eq!(
            first
                .into_iter()
                .chain(second)
                .chain(third)
                .map(|r| r.id)
                .collect::<Vec<_>>(),
            expected
        );
        assert_eq!(db.count().unwrap(), 138);
    }

    #[test]
    fn capture_returns_compact_preview_and_marks_without_an_extra_lookup() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        let text = format!("  中文\r\n\t😀   {}", "字".repeat(200));
        let first = db.capture_row(&text, "fixture").unwrap();
        assert!(first.inserted);
        assert!(first.row.preview.starts_with("中文 😀 字"));
        assert_eq!(first.row.preview.chars().count(), 160);
        db.set_favorite(first.row.id, true).unwrap();
        db.set_pinned(first.row.id, true).unwrap();
        let again = db.capture_row(&text, "fixture").unwrap();
        assert_eq!(again.row.id, first.row.id);
        assert!(!again.inserted);
        assert!(again.row.favorite() && again.row.pinned());
        assert!(again.row.last_used_at > first.row.last_used_at);
        assert_eq!(db.page("", Filter::All, None).unwrap(), [again.row]);
        assert_eq!(
            db.content(first.row.id).unwrap().as_deref(),
            Some(text.as_str())
        );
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
    fn hover_preview_limits_unicode_and_keeps_full_copy_content() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        let text = "中😀".repeat(6_000);
        let id = db.capture(&text, "fixture").unwrap();
        assert_eq!(db.hover_content(id).unwrap().unwrap(), "中😀".repeat(2_048));
        assert_eq!(db.content(id).unwrap().as_deref(), Some(text.as_str()));
        assert!(db.hover_content(id + 1).unwrap().is_none());
    }

    #[test]
    fn fast_read_only_search_keeps_literal_like_results_and_rejects_writes() {
        let dir = tempfile::tempdir().unwrap();
        let writer = Database::open(dir.path()).unwrap();
        for text in [
            "mixed CaSe",
            "含%_中文😀内容",
            "row with back\\slash",
            "prefix\0suffix",
            "something else",
        ] {
            writer.capture(text, "test").unwrap();
        }
        let reader = Database::open_read_only(dir.path()).unwrap();
        assert!(reader.capture("reader must not write", "test").is_err());
        for text in ["case", "中文😀", "%_", "\\", "prefix\0suffix", "missing"] {
            let expected = writer.page(text, Filter::All, None).unwrap();
            assert_eq!(
                reader.background_page(text, Filter::All, None).unwrap(),
                expected
            );
        }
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
    fn zero_retention_keeps_ancient_text_but_enforces_the_count_limit() {
        let (_dir, mut db) = fixture();
        let id = db.capture("keep ancient clipboard text", "").unwrap();
        let now = now_ms();
        db.conn
            .execute("UPDATE clips SET last_used_at=0 WHERE id=?1", [id])
            .unwrap();
        assert_eq!(db.cleanup_at(now, 0, 2).unwrap(), 0);
        assert!(db.content(id).unwrap().is_some());

        let recent = db.capture("new clipboard text", "").unwrap();
        assert_eq!(db.cleanup_at(now, 0, 1).unwrap(), 1);
        assert!(db.content(id).unwrap().is_none());
        assert!(db.content(recent).unwrap().is_some());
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
    fn read_and_write_connections_share_performance_settings() {
        let (dir, writer) = fixture();
        for db in [writer, Database::open_read_only(dir.path()).unwrap()] {
            let get = |name| {
                db.conn
                    .pragma_query_value(None, name, |row| row.get::<_, i64>(0))
                    .unwrap()
            };
            assert_eq!(
                (get("synchronous"), get("cache_size"), get("temp_store")),
                (1, -512, 2)
            );
        }
        println!(
            "P6 PRAGMA synchronous=NORMAL cache_size=-512 temp_store=MEMORY (reader and writer)"
        );
    }

    #[test]
    fn stamp_seeks_both_index_ranges_and_orders_across_connections() {
        let (dir, first) = fixture();
        let second = Database::open(dir.path()).unwrap();
        let sql = format!("EXPLAIN QUERY PLAN SELECT {NEXT_STAMP}");
        let mut plan = first.conn.prepare(&sql).unwrap();
        let details: Vec<_> = plan
            .query_map([now_ms()], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            details
                .iter()
                .filter(|s| s.contains("SEARCH clips USING COVERING INDEX clips_order"))
                .count(),
            2
        );
        assert!(!details.iter().any(|s| s.contains("SCAN clips")));
        println!("P6 timestamp query: {}", details.join(" | "));
        let seed = first.capture("future pinned clip", "").unwrap();
        first.set_pinned(seed, true).unwrap();
        let future = now_ms() + 100_000;
        first
            .conn
            .execute(
                "UPDATE clips SET last_used_at=?1 WHERE id=?2",
                params![future, seed],
            )
            .unwrap();
        let one = first.capture_row("first", "").unwrap().row;
        let two = std::thread::spawn(move || second.capture_row("second", "").unwrap().row)
            .join()
            .unwrap();
        assert_eq!(one.last_used_at, future + 1);
        assert_eq!(two.last_used_at, future + 2);
        assert_eq!(first.touch(one.id).unwrap(), future + 3);
    }

    #[test]
    fn cleanup_only_drops_excess_rows_in_reverse_display_order() {
        let (_dir, mut db) = fixture();
        let favorite = db.capture("favorite", "").unwrap();
        let pinned = db.capture("both", "").unwrap();
        let oldest = db.capture("tied older id", "").unwrap();
        let newer = db.capture("tied newer id", "").unwrap();
        db.set_favorite(favorite, true).unwrap();
        db.set_favorite(pinned, true).unwrap();
        db.set_pinned(pinned, true).unwrap();
        db.conn
            .execute("UPDATE clips SET last_used_at=42", [])
            .unwrap();
        for cap in [5, 4] {
            assert!(db.cleanup_ids_at(100, 0, cap).unwrap().is_empty());
        }
        assert_eq!(db.cleanup_ids_at(100, 0, 3).unwrap(), [oldest]);
        assert_eq!(db.cleanup_ids_at(100, 0, 1).unwrap(), [newer]);
        assert!(db.cleanup_ids_at(100, 0, 1).unwrap().is_empty());
        assert!(db.content(favorite).unwrap().is_some());
        assert!(db.content(pinned).unwrap().is_some());
    }

    #[test]
    fn failed_cleanup_releases_writer_before_waiting() {
        let (dir, db) = fixture();
        let (feed, changes) = crate::history::Feed::channel();
        let notify = (feed, eframe::egui::Context::default());
        let invalid_dir = dir.path().join(DATABASE);
        assert!(CleanupWorker::cleanup_once(&invalid_dir, 1, 100, Some(&notify)).is_err());
        assert!(notify.0.try_write_order().is_some());
        db.conn.execute("DROP TABLE clips", []).unwrap();
        assert!(CleanupWorker::cleanup_once(dir.path(), 1, 100, Some(&notify)).is_err());
        assert!(notify.0.try_write_order().is_some());
        assert!(changes.try_recv().is_err());
    }

    #[test]
    fn cleanup_runs_immediately_and_then_after_the_interval() {
        fn expire(db: &Database, text: &str) -> i64 {
            let id = db.capture(text, "").unwrap();
            db.conn
                .execute("UPDATE clips SET last_used_at=0 WHERE id=?1", [id])
                .unwrap();
            id
        }
        fn wait_removed(db: &Database, id: i64) {
            let deadline = Instant::now() + Duration::from_secs(2);
            while db.content(id).unwrap().is_some() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(db.content(id).unwrap().is_none());
        }
        let (dir, db) = fixture();
        let startup = expire(&db, "expired before startup");
        {
            let _worker = CleanupWorker::start_with_interval(
                dir.path().to_path_buf(),
                1,
                100,
                Duration::from_secs(60),
            )
            .unwrap();
            wait_removed(&db, startup);
        }
        let _worker = CleanupWorker::start_with_interval(
            dir.path().to_path_buf(),
            1,
            100,
            Duration::from_millis(50),
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(60));
        let recurring = expire(&db, "expired after startup");
        wait_removed(&db, recurring);
        println!("P6 CleanupWorker: immediate and recurring cleanup without a UI frame");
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
