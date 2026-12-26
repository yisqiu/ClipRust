use crate::db::{Cursor, Database, Filter, RowLite};
use eframe::egui::Context;
use std::{
    path::PathBuf,
    sync::mpsc::{self, Receiver, Sender},
    time::Instant,
};

pub struct Query {
    pub generation: u64,
    pub revision: u64,
    pub directory: PathBuf,
    pub text: String,
    pub filter: Filter,
    pub after: Option<Cursor>,
    pub reset: bool,
    pub submitted: Instant,
}

pub struct Reply {
    pub query: Query,
    pub rows: Result<Vec<RowLite>, String>,
}

pub struct Search {
    send: Sender<Option<Query>>,
    pub replies: Receiver<Reply>,
}

impl Search {
    pub fn start(ctx: Context) -> std::io::Result<Self> {
        let (send, queries) = mpsc::channel::<Option<Query>>();
        let (results, replies) = mpsc::channel();
        std::thread::Builder::new()
            .name("cliprust-search".into())
            .spawn(move || {
                let mut reader = None;
                while let Ok(mut query) = queries.recv() {
                    while let Ok(latest) = queries.try_recv() {
                        query = latest;
                    }
                    let Some(query) = query else {
                        reader = None;
                        continue;
                    };
                    let rows = (|| {
                        if !matches!(&reader, Some((path, _)) if path == &query.directory) {
                            reader = Some((
                                query.directory.clone(),
                                Database::open_read_only(&query.directory)?,
                            ));
                        }
                        reader.as_ref().unwrap().1.background_page(
                            &query.text,
                            query.filter,
                            query.after,
                        )
                    })()
                    .map_err(|error| error.to_string());
                    if results.send(Reply { query, rows }).is_err() {
                        break;
                    }
                    crate::instance::wake_ui(&ctx);
                }
            })?;
        Ok(Self { send, replies })
    }

    pub fn submit(&self, query: Query) -> bool {
        self.send.send(Some(query)).is_ok()
    }

    // Drop the read connection (and its mapped history) without blocking the UI.
    pub fn release_reader(&self) {
        let _ = self.send.send(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires the independent 100000-row performance fixture"]
    fn p3_search_fixture_timings() {
        let directory = PathBuf::from(std::env::var_os("CLIPRUST_P3_FIXTURE").unwrap());
        let db = Database::open_read_only(&directory).unwrap();
        assert_eq!(db.count().unwrap(), 100_000);
        let worker = Search::start(Context::default()).unwrap();
        let mut generation = 0;
        for (text, expected) in [("Fixture", 50), ("10000", 2), ("P1NeedleNoMatch", 0)] {
            let mut samples = Vec::new();
            for _ in 0..7 {
                generation += 1;
                let submitted = Instant::now();
                assert!(worker.submit(Query {
                    generation,
                    revision: 0,
                    directory: directory.clone(),
                    text: text.into(),
                    filter: Filter::All,
                    after: None,
                    reset: true,
                    submitted,
                }));
                let reply = worker
                    .replies
                    .recv_timeout(std::time::Duration::from_secs(3))
                    .unwrap();
                let elapsed = submitted.elapsed().as_secs_f64() * 1000.0;
                assert_eq!(reply.query.generation, generation);
                assert_eq!(reply.rows.unwrap().len(), expected);
                samples.push(elapsed);
            }
            samples.sort_by(f64::total_cmp);
            println!(
                "P3 fixture {text:?} worker turnaround median={:.2}ms min={:.2}ms max={:.2}ms",
                samples[3], samples[0], samples[6]
            );
        }
    }
}
