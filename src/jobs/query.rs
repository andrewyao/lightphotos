// SPDX-License-Identifier: MIT OR Apache-2.0

//! A search off the UI thread: one worker turns the query into its SigLIP2
//! vector and ranks a folder's indexed photos against it. The model loads on
//! the first query and stays loaded while the pool lives, so the App keeps
//! the pool while a search shows and drops it after.

use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use crate::jobs::index::{photo_key, vector_config};
use crate::search::store::SearchStore;
use crate::search::vector::{matches, QueryEncoder};
use crate::worker_pool::WorkerPool;

pub struct QueryRequest {
    /// Tells this query's answer from an earlier one's.
    pub id: u64,
    pub text: String,
    pub catalog_dir: PathBuf,
    /// The photos to search.
    pub photos: Vec<PathBuf>,
}

pub struct Matches {
    /// Best first.
    pub photos: Vec<PathBuf>,
    /// The photos the index lacks, so the search could not look at them.
    pub unindexed: Vec<PathBuf>,
}

pub struct QueryPool {
    pool: WorkerPool<QueryRequest, Matches>,
}

/// The model, and the last query with its vector: a search runs again
/// whenever more of the folder is indexed.
#[derive(Default)]
struct Worker {
    encoder: Option<QueryEncoder>,
    last: Option<(String, Vec<f32>)>,
}

impl QueryPool {
    /// `None` when the worker could not start.
    pub fn new(model_dir: PathBuf) -> Option<Self> {
        let worker = Mutex::new(Worker::default());
        let run = move |req: &QueryRequest| -> Result<Matches, String> {
            let store = SearchStore::open(&req.catalog_dir).map_err(|e| e.to_string())?;
            let config = vector_config(&store).map_err(|e| e.to_string())?;
            let mut worker = worker.lock().unwrap_or_else(PoisonError::into_inner);
            let Worker { encoder, last } = &mut *worker;
            let query = match last.take() {
                Some((text, vec)) if text == req.text => vec,
                _ => {
                    let encoder = match encoder {
                        Some(encoder) => encoder,
                        None => encoder
                            .insert(QueryEncoder::load(&model_dir).map_err(|e| e.to_string())?),
                    };
                    encoder.embed(&req.text).map_err(|e| e.to_string())?
                }
            };
            let (photos, unindexed) = store
                .vectors(&req.photos, config, query.len(), photo_key)
                .map_err(|e| e.to_string())?;
            let photos = matches(&query, &photos);
            *last = Some((req.text.clone(), query));
            Ok(Matches { photos, unindexed })
        };
        let pool = WorkerPool::spawn("query", 1, || {}, run, |_| "the search panicked".into());
        (pool.workers() > 0).then_some(Self { pool })
    }

    pub fn submit(&mut self, req: QueryRequest) {
        self.pool.submit(req);
    }

    /// Each finished search's id and answer.
    pub fn poll(&mut self) -> Vec<(u64, Result<Matches, String>)> {
        self.pool
            .poll()
            .into_iter()
            .map(|(req, result)| (req.id, result))
            .collect()
    }
}
