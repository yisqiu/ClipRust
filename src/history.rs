use crate::{
    config::Result,
    db::{CapturedRow, Cursor, Database, Filter, PAGE_SIZE, RowLite, contains_ascii_folded},
};
use std::sync::{Arc, Mutex, mpsc};

pub enum Change {
    Captured {
        value: CapturedRow,
        matching_query: Option<u64>,
    },
    Removed(Vec<i64>),
}

/// Conveys writes and just enough search context to classify new text on
/// the writer thread, before the original clipboard string is dropped.
#[derive(Clone)]
pub struct Feed {
    send: mpsc::Sender<Change>,
    search: Arc<Mutex<(u64, String)>>,
    write_order: Arc<Mutex<()>>,
}

impl Feed {
    pub fn channel() -> (Self, mpsc::Receiver<Change>) {
        let (send, recv) = mpsc::channel();
        (
            Self {
                send,
                search: Arc::new(Mutex::new((0, String::new()))),
                write_order: Arc::new(Mutex::new(())),
            },
            recv,
        )
    }

    /// Hold across a database write and its publication so a pending capture
    /// cannot overwrite newer favorite/pin state from a local mutation.
    pub fn write_order(&self) -> std::sync::MutexGuard<'_, ()> {
        self.write_order
            .lock()
            .expect("history write order poisoned")
    }
    pub fn try_write_order(&self) -> Option<std::sync::MutexGuard<'_, ()>> {
        self.write_order.try_lock().ok()
    }

    pub fn watch(&self, query: &str) -> u64 {
        let mut active = self.search.lock().expect("search context poisoned");
        if active.1 != query {
            active.0 = active.0.wrapping_add(1);
            active.1.clear();
            active.1.push_str(query);
        }
        active.0
    }

    pub fn captured(&self, value: CapturedRow, text: &str) -> bool {
        let matching_query = {
            let active = self.search.lock().expect("search context poisoned");
            let query = active.1.as_bytes();
            (!query.is_empty() && contains_ascii_folded(text.as_bytes(), query)).then_some(active.0)
        };
        self.send
            .send(Change::Captured {
                value,
                matching_query,
            })
            .is_ok()
    }

    pub fn removed(&self, mut ids: Vec<i64>) -> bool {
        if ids.is_empty() {
            return false;
        }
        ids.sort_unstable();
        self.send.send(Change::Removed(ids)).is_ok()
    }
}

/// A resident prefix of the ordered DB results. `after` is the last
/// queried key, not necessarily the key at the end of the current Vec.
pub struct Page {
    rows: Vec<RowLite>,
    after: Option<Cursor>,
    exhausted: bool,
    budget: usize,
}

impl Page {
    pub fn load(db: &Database, query: &str, filter: Filter) -> Result<Self> {
        let rows = db.page(query, filter, None)?;
        Ok(Self::from_batch(rows))
    }

    pub fn from_batch(rows: Vec<RowLite>) -> Self {
        Self {
            after: rows.last().map(RowLite::cursor),
            exhausted: rows.len() < PAGE_SIZE,
            rows,
            budget: PAGE_SIZE,
        }
    }

    pub fn rows(&self) -> &[RowLite] {
        &self.rows
    }

    pub fn capacity(&self) -> usize {
        self.rows.capacity()
    }

    pub fn more(&mut self, db: &Database, query: &str, filter: Filter) -> Result<usize> {
        if self.exhausted {
            return Ok(0);
        }
        let batch = db.page(query, filter, self.after)?;
        Ok(self.append(batch))
    }

    pub fn next_cursor(&self) -> Option<Cursor> {
        if self.exhausted { None } else { self.after }
    }

    pub fn append(&mut self, batch: Vec<RowLite>) -> usize {
        let fetched = batch.len();
        self.exhausted = fetched < PAGE_SIZE;
        if let Some(last) = batch.last() {
            self.after = Some(last.cursor());
        }
        self.budget = self.budget.saturating_add(PAGE_SIZE);
        self.rows.extend(batch);
        fetched
    }

    pub fn remove(&mut self, id: i64) {
        if let Some(index) = self.rows.iter().position(|row| row.id == id) {
            self.rows.remove(index);
        }
    }

    pub fn prune(&mut self, deleted_sorted: &[i64]) {
        self.rows
            .retain(|row| deleted_sorted.binary_search(&row.id).is_err());
    }

    pub fn upsert(&mut self, row: RowLite) {
        self.remove(row.id);
        let key = row.cursor();
        // A pinned row which has just been unpinned may now belong after
        // unseen pinned rows. Don't advance the cursor past that unseen range.
        if !self.exhausted && self.after.is_some_and(|after| key < after) {
            return;
        }
        let index = self.rows.partition_point(|other| other.cursor() > key);
        if self.rows.len() >= self.budget && index == self.rows.len() {
            self.exhausted = false;
            return;
        }
        if self.rows.len() >= self.budget {
            self.rows.pop();
            self.exhausted = false;
        }
        self.rows.insert(index, row);
        if !self.exhausted && self.rows.len() == self.budget {
            self.after = self.rows.last().map(RowLite::cursor);
        }
    }

    pub fn shrink_to_head(&mut self) {
        if self.rows.len() > PAGE_SIZE {
            self.rows.truncate(PAGE_SIZE);
            self.exhausted = false;
        }
        self.budget = PAGE_SIZE;
        self.after = self.rows.last().map(RowLite::cursor);
        self.rows.shrink_to_fit();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_classification_keeps_literal_ascii_case_and_unicode_semantics() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        let row = db.capture_row("fixture", "").unwrap().row;
        let (feed, rx) = Feed::channel();
        for text in ["first A%_ß 日本", "a%_ẞ", "末尾aBc", "", "abc", "a__"] {
            for query in ["", "a%_ß", "%_", "日", "末尾ABC", "末尾abc!", "B", "ẞ"] {
                let generation = feed.watch(query);
                let expected = !query.is_empty()
                    && text
                        .as_bytes()
                        .windows(query.len())
                        .any(|part| part.eq_ignore_ascii_case(query.as_bytes()));
                assert!(feed.captured(
                    CapturedRow {
                        row: row.clone(),
                        inserted: false
                    },
                    text
                ));
                let Change::Captured { matching_query, .. } = rx.try_recv().unwrap() else {
                    panic!("unexpected change");
                };
                assert_eq!(
                    matching_query,
                    expected.then_some(generation),
                    "{text:?} {query:?}"
                );
            }
        }
    }

    #[test]
    #[ignore = "manual active-search clipboard classification benchmark"]
    fn capture_match_benchmark() {
        use std::{hint::black_box, time::Instant};
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        let row = db.capture_row("benchmark payload", "").unwrap().row;
        let (feed, rx) = Feed::channel();
        let generation = feed.watch("nEedle_日本");
        for size in [1024, 1024 * 1024, 10 * 1024 * 1024] {
            for hit in [false, true] {
                let suffix = if hit { "NEEDLE_日本" } else { "" };
                let text = "a".repeat(size - suffix.len()) + suffix;
                let runs = if size < 2048 { 128 } else { 4 };
                let mut samples = Vec::new();
                for round in 0..12 {
                    let start = Instant::now();
                    for _ in 0..runs {
                        assert!(feed.captured(
                            CapturedRow {
                                row: row.clone(),
                                inserted: false,
                            },
                            black_box(&text)
                        ));
                        let Change::Captured { matching_query, .. } = rx.try_recv().unwrap() else {
                            panic!("unexpected change");
                        };
                        assert_eq!(matching_query, hit.then_some(generation));
                    }
                    if round > 0 {
                        samples.push(start.elapsed().as_secs_f64() * 1e6 / f64::from(runs));
                    }
                }
                samples.sort_by(f64::total_cmp);
                println!(
                    "bytes={size} hit={hit} n={} median_us={:.3} min_us={:.3} max_us={:.3}",
                    samples.len(),
                    samples[samples.len() / 2],
                    samples[0],
                    samples[samples.len() - 1]
                );
            }
        }
    }

    #[test]
    fn unpinning_loaded_entry_does_not_skip_unseen_pinned_rows() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        for i in 0..120 {
            let id = db.capture(&format!("Record {i}"), "fixture").unwrap();
            db.set_pinned(id, true).unwrap();
        }
        let mut page = Page::load(&db, "", Filter::All).unwrap();
        let mut unpinned = page.rows()[0].clone();
        db.set_pinned(unpinned.id, false).unwrap();
        unpinned.set_pinned(false);
        page.upsert(unpinned);
        assert_eq!(page.rows().len(), 49);
        assert_eq!(page.more(&db, "", Filter::All).unwrap(), 50);
        assert_eq!(page.more(&db, "", Filter::All).unwrap(), 21);
        let ids = page.rows().iter().map(|r| r.id).collect::<Vec<_>>();
        let expected = db
            .search("", Filter::All)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>();
        assert_eq!(ids, expected);
        page.shrink_to_head();
        assert_eq!(page.rows().len(), PAGE_SIZE);
        assert_eq!(page.capacity(), PAGE_SIZE);
    }

    #[test]
    fn new_writes_reorder_hot_page_and_evicted_tail_remains_paginatable() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        for i in 0..75 {
            db.capture(&format!("Record {i}"), "fixture").unwrap();
        }
        let mut page = Page::load(&db, "", Filter::All).unwrap();
        for i in 75..95 {
            page.upsert(
                db.capture_row(&format!("Record {i}"), "fixture")
                    .unwrap()
                    .row,
            );
        }
        page.upsert(db.capture_row("Record 3", "fixture").unwrap().row);
        assert_eq!(page.rows().len(), PAGE_SIZE);
        // Only upsert calls were made above; no read was needed to preserve the order.
        assert_eq!(page.more(&db, "", Filter::All).unwrap(), 45);
        let keys = page.rows().iter().map(RowLite::cursor).collect::<Vec<_>>();
        assert!(keys.windows(2).all(|pair| pair[0] > pair[1]));
        assert_eq!(page.rows().len(), 95);
    }
    #[test]
    fn entire_100000_record_history_paginates_in_order_and_shrinks_to_50() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        let seed = rusqlite::Connection::open(dir.path().join(crate::config::DATABASE)).unwrap();
        seed.execute_batch(
            "WITH RECURSIVE seq(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM seq WHERE i<100000)
             INSERT INTO clips(id,content,hash,source_app,char_count,created_at,last_used_at,pinned)
             SELECT i,printf('Synthetic clipboard %06d',i),CAST(printf('%032d',i) AS BLOB),
             'fixture',26,42,42,i%11=0 FROM seq;",
        )
        .unwrap();
        let mut page = Page::load(&db, "", Filter::All).unwrap();
        assert_eq!(page.rows().len(), PAGE_SIZE);
        let mut pages = 1;
        while page.more(&db, "", Filter::All).unwrap() > 0 {
            pages += 1;
        }
        assert_eq!(pages, 2_000);
        assert_eq!(page.rows().len(), 100_000);
        assert!(
            page.rows()
                .windows(2)
                .all(|r| r[0].cursor() > r[1].cursor())
        );
        assert_eq!(
            page.rows()
                .iter()
                .map(|row| row.id)
                .collect::<std::collections::HashSet<_>>()
                .len(),
            100_000
        );
        let before = page.capacity();
        page.shrink_to_head();
        assert_eq!(page.rows().len(), PAGE_SIZE);
        assert_eq!(page.capacity(), PAGE_SIZE);
        println!(
            "P2: initial=50, loaded=100000, keyset_pages={pages}, capacity={before}->{}",
            page.capacity()
        );
    }
}
