// SPDX-License-Identifier: MIT OR Apache-2.0

//! "Index for Search": the App side of `crate::jobs::index`. It asks once
//! before downloading the model, queues the photos the catalog's index lacks,
//! keeps the worker fed, and stores each vector as it lands. The index is the
//! catalog's, so a run carries on across a folder change.

use super::*;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use native::Search;

/// Whether this build can search. The browser has no room for the model, and
/// the App Store build has no network entitlement to download it with.
pub(crate) const OFFERED: bool = cfg!(all(not(target_arch = "wasm32"), not(feature = "app-store")));

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use super::*;

    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, OnceLock};

    use crate::jobs::index::{photo_key, IndexPool, IndexRequest};
    use crate::jobs::photo_job::PhotoJob;
    use crate::search::models::{ModelError, ModelStore, SIGLIP2};
    use crate::search::store::{ConfigId, SearchStore};

    static MODELS_DIR_OVERRIDE: OnceLock<PathBuf> = OnceLock::new();

    /// Where `--drive` finds the models. Models are pinned and hashed, so a
    /// drive run shares the person's copy rather than downloading its own.
    pub(crate) fn override_models_dir(dir: PathBuf) {
        let _ = MODELS_DIR_OVERRIDE.set(dir);
    }

    pub(crate) fn models_dir() -> Option<PathBuf> {
        if let Some(dir) = MODELS_DIR_OVERRIDE.get() {
            return Some(dir.clone());
        }
        Some(crate::persist::prefs::config_dir()?.join("models"))
    }

    #[derive(Default)]
    pub(crate) struct Search {
        /// The open catalog's index and its directory, opened on first use.
        store: Option<(PathBuf, SearchStore, ConfigId)>,
        pool: Option<IndexPool>,
        job: Option<PhotoJob>,
        download: Option<Download>,
        /// Photos waiting on the person's answer to the download question.
        asking: Option<Vec<PathBuf>>,
    }

    struct Download {
        done: Arc<AtomicU64>,
        cancel: Arc<AtomicBool>,
        thread: std::thread::JoinHandle<Result<(), ModelError>>,
        /// The photos to index once it lands.
        then: Vec<PathBuf>,
    }

    impl App {
        /// Index the selection, every photo of a selected group included, or
        /// in the Loupe the photo on screen.
        pub(crate) fn index_selection(&mut self) {
            let paths = if !self.group_picks().is_empty() {
                self.action_paths()
            } else if self.mode == ViewMode::Loupe {
                self.selected_path().into_iter().collect()
            } else {
                self.selected_member_paths()
            };
            self.index_paths(paths);
        }

        /// Index every photo in the grid, group members included.
        pub(crate) fn index_all(&mut self) {
            self.index_paths(self.all_member_paths());
        }

        pub(crate) fn index_paths(&mut self, paths: Vec<PathBuf>) {
            if !OFFERED || paths.is_empty() {
                return;
            }
            let Some(models) = models_dir().map(ModelStore::new) else {
                self.set_status(StatusKind::Error, crate::i18n::t().no_models_dir.into());
                return;
            };
            if let Some(download) = self.search.download.as_mut() {
                download.then.extend(paths);
            } else if models.is_ready(&SIGLIP2) {
                self.queue_for_index(paths);
            } else {
                self.search.asking = Some(paths);
            }
            self.request_redraw();
        }

        /// `photo.index`: the selection as Index for Search takes it, or the
        /// photos named.
        pub(crate) fn index_photos_from_command(
            &mut self,
            photos: &crate::command::Photos,
            paths: Vec<PathBuf>,
        ) -> Result<(), crate::command::CommandError> {
            if photos.is_selected() {
                self.index_selection();
            } else {
                self.index_paths(paths);
            }
            Ok(())
        }

        /// The photos waiting on the download question, while it is asked.
        pub(crate) fn search_model_asked(&self) -> bool {
            self.search.asking.is_some()
        }

        pub(crate) fn answer_search_model(&mut self, download: bool) {
            let Some(then) = self.search.asking.take() else {
                return;
            };
            if !download {
                return;
            }
            let Some(root) = models_dir() else {
                return;
            };
            let done = Arc::new(AtomicU64::new(0));
            let cancel = Arc::new(AtomicBool::new(false));
            let (d, c) = (Arc::clone(&done), Arc::clone(&cancel));
            let spawned = std::thread::Builder::new()
                .name("model-download".into())
                .spawn(move || {
                    ModelStore::new(root).download(
                        &SIGLIP2,
                        &|got, _| d.store(got, Ordering::Relaxed),
                        &c,
                    )
                });
            match spawned {
                Ok(thread) => {
                    self.search.download = Some(Download {
                        done,
                        cancel,
                        thread,
                        then,
                    })
                }
                Err(e) => self.set_status(StatusKind::Error, e.to_string()),
            }
            self.request_redraw();
        }

        /// `(bytes so far, total)` while the model downloads.
        pub(crate) fn search_model_progress(&self) -> Option<(u64, u64)> {
            let d = self.search.download.as_ref()?;
            Some((d.done.load(Ordering::Relaxed), SIGLIP2.download_bytes()))
        }

        /// Opens the catalog's index, or reopens it after a catalog switch.
        fn search_store(&mut self) -> Result<(&mut SearchStore, ConfigId), String> {
            let dir = self.catalog.at().path().to_path_buf();
            if self.search.store.as_ref().is_none_or(|(d, ..)| *d != dir) {
                let store = SearchStore::open(&dir).map_err(|e| e.to_string())?;
                let config = store
                    .config("vector", SIGLIP2.repo, SIGLIP2.revision)
                    .map_err(|e| e.to_string())?;
                self.search.store = Some((dir, store, config));
            }
            match self.search.store.as_mut() {
                Some((_, store, config)) => Ok((store, *config)),
                None => Err("the search index did not open".into()),
            }
        }

        fn queue_for_index(&mut self, paths: Vec<PathBuf>) {
            let t = crate::i18n::t();
            let stale = match self.search_store().and_then(|(store, config)| {
                store
                    .stale(&paths, config, photo_key)
                    .map_err(|e| e.to_string())
            }) {
                Ok(stale) => stale,
                Err(e) => {
                    self.set_status(StatusKind::Error, e);
                    return;
                }
            };
            if stale.is_empty() && self.search.job.is_none() {
                self.set_status(StatusKind::Success, (t.indexed_n)(paths.len()));
                return;
            }
            self.search
                .job
                .get_or_insert_with(PhotoJob::default)
                .add(stale);
            self.pump_indexing();
        }

        /// Land the download and finished vectors, and refill the worker.
        /// Returns true while indexing work is outstanding.
        pub(crate) fn pump_indexing(&mut self) -> bool {
            let t = crate::i18n::t();
            if self
                .search
                .download
                .as_ref()
                .is_some_and(|d| d.thread.is_finished())
            {
                if let Some(d) = self.search.download.take() {
                    match d.thread.join() {
                        Ok(Ok(())) => self.queue_for_index(d.then),
                        Ok(Err(ModelError::Cancelled)) => {}
                        Ok(Err(e)) => self.set_status(StatusKind::Error, e.to_string()),
                        Err(_) => {
                            self.set_status(StatusKind::Error, t.model_download_failed.into())
                        }
                    }
                }
            }

            let outcomes = self
                .search
                .pool
                .as_mut()
                .map(IndexPool::poll)
                .unwrap_or_default();
            let landed = !outcomes.is_empty();
            for o in outcomes {
                let ours = self
                    .search
                    .job
                    .as_mut()
                    .is_some_and(|job| job.finish(&o.path, o.result.is_ok()));
                if !ours {
                    continue;
                }
                match o.result {
                    Ok(vec) => {
                        let stored = self.search_store().and_then(|(store, config)| {
                            store
                                .put_vector(&o.path, o.key, config, &vec)
                                .map_err(|e| e.to_string())
                        });
                        if let Err(e) = stored {
                            eprintln!("[search] {}: {e}", o.path.display());
                        }
                    }
                    Err(e) => eprintln!("[search] {}: {e}", o.path.display()),
                }
            }

            if self.search.job.is_some() && self.search.pool.is_none() {
                self.search.pool =
                    models_dir().and_then(|m| IndexPool::new(ModelStore::new(m).dir(&SIGLIP2)));
            }
            if let (Some(job), Some(pool)) = (self.search.job.as_mut(), self.search.pool.as_mut()) {
                for path in job.take(pool.capacity()) {
                    // A photo that can't be read fails on the worker, which
                    // says why.
                    let key = photo_key(&path).unwrap_or(0);
                    pool.submit(IndexRequest { path, key });
                }
            }

            if self.search.job.as_ref().is_some_and(PhotoJob::is_finished) {
                if let Some(job) = self.search.job.take() {
                    let (done, total) = job.progress();
                    let (kind, msg) = match job.failed() {
                        0 => (StatusKind::Success, (t.indexed_n)(total)),
                        failed => (StatusKind::Error, (t.indexed_partial)(done - failed, total)),
                    };
                    self.set_status(kind, msg);
                }
            }
            // The model holds over a gigabyte; let it go once the run is over.
            if self.search.job.is_none() && !self.search.pool.as_ref().is_some_and(IndexPool::busy)
            {
                self.search.pool = None;
            }
            if landed {
                self.request_redraw();
            }
            self.search.download.is_some()
                || self.search.job.is_some()
                || self.search.pool.as_ref().is_some_and(IndexPool::busy)
        }

        /// Stop the run, or the download. A photo already on the worker
        /// finishes there and is dropped.
        pub(crate) fn cancel_indexing(&mut self) {
            if let Some(d) = self.search.download.as_ref() {
                d.cancel.store(true, Ordering::Relaxed);
            }
            let Some(job) = self.search.job.take() else {
                return;
            };
            let (done, total) = job.progress();
            self.set_status(
                StatusKind::Info,
                (crate::i18n::t().indexing_stopped)(done, total),
            );
            self.request_redraw();
        }

        /// `(done, total)` while a run is going.
        pub(crate) fn index_progress(&self) -> Option<(usize, usize)> {
            self.search.job.as_ref().map(PhotoJob::progress)
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use native::{models_dir, override_models_dir};

#[cfg(target_arch = "wasm32")]
impl App {
    pub(crate) fn index_photos_from_command(
        &mut self,
        _photos: &crate::command::Photos,
        _paths: Vec<PathBuf>,
    ) -> Result<(), crate::command::CommandError> {
        Err(crate::command::CommandError::Failed {
            reason: "search runs only in the desktop app".into(),
        })
    }

    pub(crate) fn index_progress(&self) -> Option<(usize, usize)> {
        None
    }

    pub(crate) fn search_model_progress(&self) -> Option<(u64, u64)> {
        None
    }
}
