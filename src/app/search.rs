// SPDX-License-Identifier: MIT OR Apache-2.0

//! Search, and the "Index for Search" run that feeds it: the App side of
//! `crate::jobs::index` and `crate::jobs::query`. Indexing queues the photos
//! the catalog's index lacks, keeps the workers fed, and they save what they
//! find. The index is the catalog's, so a run carries on across a
//! folder change. Without the model a search is by word: file names, and on
//! macOS the labels the system gives a photo.
//!
//! A search of the catalog, from the header's field, opens a page of its own
//! (`results`). A search of the open folder narrows and orders the Grid
//! like its other filters, and ends with the folder.

use super::*;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use native::{model_ready, Search, SearchQuestion, SearchScope};

/// Whether this build can search. The browser has no room for the model, and
/// the App Store build has no network entitlement to download it with.
pub(crate) const OFFERED: bool = cfg!(all(not(target_arch = "wasm32"), not(feature = "app-store")));

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use super::*;

    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, OnceLock};

    use crate::jobs::index::{photo_key, Configs, IndexPool, IndexRequest, Wants, LABELS_OFFERED};
    use crate::jobs::photo_job::PhotoJob;
    use crate::jobs::query::{QueryPool, QueryRequest, Scope};
    use crate::search::models::{ModelError, ModelStore, SIGLIP2};
    use crate::search::store::SearchStore;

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

    /// Whether the search model is downloaded.
    pub(crate) fn model_ready() -> bool {
        models_dir().is_some_and(|dir| ModelStore::new(dir).is_ready(&SIGLIP2))
    }

    /// Set once the user has said whether they want Search.
    const ENABLED_PREF: &str = "search";

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    enum Choice {
        /// Also what a test or a drive run has, since no launch loads theirs.
        #[default]
        On,
        Off,
        NotAsked,
    }

    /// A question on screen. The model is asked about only once Search is on.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum SearchQuestion {
        TurnOn,
        DownloadModel,
    }

    /// Where a search looks. Each has its own field.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum SearchScope {
        Catalog,
        Folder,
    }

    enum Asking {
        TurnOn,
        DownloadModel(Waiting),
    }

    #[derive(Default)]
    pub(crate) struct Search {
        choice: Choice,
        /// The open catalog's index, opened on first use.
        store: Option<Store>,
        pool: Option<IndexPool>,
        job: Option<PhotoJob>,
        download: Option<Download>,
        asking: Option<Asking>,
        query: Option<Query>,
        /// What the header's field last searched for. It outlives the search
        /// when a folder opens, and goes when the user ends the search.
        catalog_text: Option<String>,
        /// The photo on the Info page and its labels, read once.
        photo_labels: Option<(PathBuf, Vec<String>)>,
        /// Holds the text model, so it lives only while a search is on.
        query_pool: Option<QueryPool>,
        /// The last query's id. Never reused, so an answer to a search that
        /// was cleared or replaced can't land in a later one.
        last_query: u64,
    }

    struct Store {
        dir: PathBuf,
        /// Whether the model was here when `configs` was read.
        model: bool,
        index: SearchStore,
        configs: Configs,
    }

    /// The photos to index once the model is here.
    type Waiting = Vec<PathBuf>;

    struct Query {
        id: u64,
        text: String,
        scope: SearchScope,
        /// Whether the answer to `id` is still out.
        running: bool,
        /// The newest answer. While a new query runs it is the last one's, so
        /// the Grid doesn't flash the whole folder between two searches.
        found: Option<Found>,
    }

    struct Found {
        /// Each match's place, 0 for the best. `None` for a search of the
        /// catalog, whose page holds only its matches.
        ranks: Option<HashMap<PathBuf, usize>>,
        unindexed: Vec<PathBuf>,
        /// Catalog folders that weren't there to search.
        missing: Vec<PathBuf>,
        unopened_months: usize,
    }

    struct Download {
        done: Arc<AtomicU64>,
        cancel: Arc<AtomicBool>,
        thread: std::thread::JoinHandle<Result<(), ModelError>>,
        then: Waiting,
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
            if !self.search_on() || paths.is_empty() {
                return;
            }
            if models_dir().is_none() {
                self.set_status(StatusKind::Error, crate::i18n::t().no_models_dir.into());
                return;
            }
            if let Some(download) = self.search.download.as_mut() {
                download.then.extend(paths);
            } else if LABELS_OFFERED || model_ready() {
                self.queue_for_index(paths);
            } else {
                self.search.asking = Some(Asking::DownloadModel(paths));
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

        /// Read the user's choice, as a launch does.
        pub(in crate::app) fn load_search_choice(&mut self) {
            let saved = crate::persist::prefs::load(ENABLED_PREF);
            self.search.choice = match saved.as_deref().map(str::trim) {
                Some("on") => Choice::On,
                Some("off") => Choice::Off,
                _ => Choice::NotAsked,
            };
        }

        /// Whether the user has Search. Off, nothing of it shows but its
        /// switch in Settings, and nothing is indexed.
        pub(crate) fn search_on(&self) -> bool {
            OFFERED && self.search.choice == Choice::On
        }

        pub(in crate::app) fn search_choice_open(&self) -> bool {
            OFFERED && self.search.choice == Choice::NotAsked
        }

        /// Turn Search on or off. On, it asks for the model next if it is
        /// missing. Off keeps the index and the model for next time.
        pub(crate) fn set_search_on(&mut self, on: bool) {
            self.search.choice = if on { Choice::On } else { Choice::Off };
            super::auto_index::save_flag(ENABLED_PREF, on);
            self.look_again_for_photos();
            if on {
                self.set_auto_index_declined(false);
                if !model_ready() {
                    self.ask_for_search_model();
                }
            } else {
                self.search.asking = None;
                self.cancel_indexing();
                self.clear_search();
                self.forget_catalog_text();
            }
            self.request_redraw();
        }

        pub(crate) fn search_question(&self) -> Option<SearchQuestion> {
            self.search.asking.as_ref().map(|a| match a {
                Asking::TurnOn => SearchQuestion::TurnOn,
                Asking::DownloadModel(_) => SearchQuestion::DownloadModel,
            })
        }

        pub(crate) fn answer_search_question(&mut self, yes: bool) {
            match self.search.asking.take() {
                Some(Asking::TurnOn) => self.set_search_on(yes),
                Some(Asking::DownloadModel(then)) => self.answer_search_model(yes, then),
                None => {}
            }
            self.request_redraw();
        }

        fn answer_search_model(&mut self, download: bool, then: Waiting) {
            self.set_auto_index_declined(!download);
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

        pub(crate) fn has_search_model(&self) -> bool {
            model_ready()
        }

        /// Opens the catalog's index, or reopens it after a catalog switch or
        /// once the model is here.
        fn search_store(&mut self) -> Result<&mut Store, String> {
            let dir = self.catalog.at().path().to_path_buf();
            let model = model_ready();
            let open = self.search.store.take();
            let store = match open.filter(|s| s.dir == dir && s.model == model) {
                Some(store) => store,
                None => {
                    let index = SearchStore::open(&dir).map_err(|e| e.to_string())?;
                    let configs = Configs::open(&index, model).map_err(|e| e.to_string())?;
                    Store {
                        dir,
                        model,
                        index,
                        configs,
                    }
                }
            };
            Ok(self.search.store.insert(store))
        }

        fn queue_for_index(&mut self, paths: Vec<PathBuf>) {
            let t = crate::i18n::t();
            let stale = match self.search_store().and_then(|s| {
                s.index
                    .stale(&paths, &s.configs.all(), photo_key)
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
                        Ok(Ok(())) => {
                            if !d.then.is_empty() {
                                self.queue_for_index(d.then);
                            }
                            self.repeat_search();
                        }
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
            let mut landed = false;
            for o in outcomes {
                if matches!(&self.search.photo_labels, Some((photo, _)) if *photo == o.path) {
                    self.search.photo_labels = None;
                    self.request_redraw();
                }
                let picked = self
                    .search
                    .job
                    .as_mut()
                    .is_some_and(|job| job.finish(&o.path, o.result.errors().next().is_none()));
                if picked || self.auto_index_queued(&o.path) {
                    for e in o.result.errors() {
                        eprintln!("[search] {}: {e}", o.path.display());
                    }
                }
                // Only a run the user asked for shows its progress.
                landed |= picked;
                self.land_auto_index(&o);
            }

            if self.search.job.is_some() {
                self.start_index_pool();
            }
            let next = match (self.search.job.as_mut(), self.search.pool.as_ref()) {
                (Some(job), Some(pool)) => job.take(pool.capacity()),
                _ => Vec::new(),
            };
            for path in next {
                self.submit_picked(path);
            }

            if self.search.job.as_ref().is_some_and(PhotoJob::is_finished) {
                if let Some(job) = self.search.job.take() {
                    let (done, total) = job.progress();
                    let (kind, msg) = match job.failed() {
                        0 => (StatusKind::Success, (t.indexed_n)(total)),
                        failed => (StatusKind::Error, (t.indexed_partial)(done - failed, total)),
                    };
                    self.set_status(kind, msg);
                    self.repeat_search();
                }
            }
            // The model holds hundreds of megabytes; let it go once the run is
            // over.
            if self.search.job.is_none()
                && !self.search.pool.as_ref().is_some_and(IndexPool::busy)
                && !self.auto_index_keeps_model()
            {
                self.search.pool = None;
            }
            if landed {
                self.request_redraw();
            }
            self.pump_query()
                || self.search.download.is_some()
                || self.search.job.is_some()
                || self.search.pool.as_ref().is_some_and(IndexPool::busy)
                    && !self.auto_index_in_flight()
        }

        fn start_index_pool(&mut self) {
            if self.search.pool.is_none() {
                self.search.pool =
                    models_dir().and_then(|m| IndexPool::new(ModelStore::new(m).dir(&SIGLIP2)));
            }
        }

        /// Whether the index worker takes another photo. Starts it if needed.
        /// A run the user asked for has it to itself.
        pub(in crate::app) fn index_worker_free(&mut self) -> bool {
            if self.search.job.is_some() {
                return false;
            }
            self.start_index_pool();
            self.search.pool.as_ref().is_some_and(|p| p.capacity() > 0)
        }

        #[cfg(test)]
        pub(in crate::app) fn search_model_question_for_test(&mut self) {
            self.search.asking = Some(Asking::DownloadModel(Vec::new()));
        }

        #[cfg(test)]
        #[cfg(not(feature = "app-store"))]
        pub(in crate::app) fn forget_search_choice_for_test(&mut self) {
            self.search.choice = Choice::NotAsked;
        }

        pub(in crate::app) fn index_worker_up(&self) -> bool {
            self.search.pool.is_some()
        }

        /// Hand the worker one photo. False when it is gone, or lacks
        /// nothing after all.
        pub(in crate::app) fn submit_for_index(&mut self, path: PathBuf) -> bool {
            photo_key(&path).is_some_and(|key| self.submit_wanted(path, key))
        }

        /// Hand the worker a photo of the user's own run, which counts each
        /// one's outcome.
        fn submit_picked(&mut self, path: PathBuf) {
            // A photo that can't be read fails on the worker, which says why.
            let key = photo_key(&path).unwrap_or(0);
            if !self.submit_wanted(path.clone(), key) {
                if let Some(job) = self.search.job.as_mut() {
                    job.finish(&path, true);
                }
            }
        }

        /// False when the photo is indexed already.
        fn submit_wanted(&mut self, path: PathBuf, key: i64) -> bool {
            let wants = self.search_store().and_then(|s| {
                let wants = s.configs.wants(&s.index, &path);
                Ok((wants.map_err(|e| e.to_string())?, s.dir.clone(), s.configs))
            });
            let (wants, catalog_dir, configs) = match wants {
                Ok(wants) => wants,
                Err(e) => {
                    eprintln!("[search] {}: {e}", path.display());
                    return false;
                }
            };
            let Some(pool) = self.search.pool.as_mut() else {
                return false;
            };
            if wants == Wants::default() {
                return false;
            }
            pool.submit(IndexRequest {
                path,
                key,
                wants,
                catalog_dir,
                configs,
            });
            true
        }

        pub(in crate::app) fn ask_to_turn_search_on(&mut self) {
            if self.search.asking.is_none() {
                self.search.asking = Some(Asking::TurnOn);
                self.request_redraw();
            }
        }

        /// Ask to download the model.
        pub(crate) fn ask_for_search_model(&mut self) {
            if self.search.download.is_none()
                && self.search.asking.is_none()
                && models_dir().is_some()
            {
                self.search.asking = Some(Asking::DownloadModel(Vec::new()));
                self.request_redraw();
            }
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

        /// Show the open folder's photos that match `text`, best first. Empty
        /// text clears the search. Does nothing in the Loupe, as `set_filter`
        /// does not.
        /// From a catalog search's page it goes back to the folder first.
        pub(crate) fn run_search(&mut self, text: &str) {
            if self.search_on() && self.mode == ViewMode::Grid {
                self.leave_results();
            }
            if self.open_dir().is_some() {
                self.search(text, SearchScope::Folder);
            }
        }

        /// Show the catalog's photos that match `text`, on a page of their
        /// own, from any screen. Empty text leaves the page. While Search is
        /// off it asks to turn it on.
        pub(crate) fn search_catalog(&mut self, text: &str) {
            if text.trim().is_empty() {
                self.forget_catalog_text();
                if self.search_text_in(SearchScope::Catalog).is_some() {
                    self.enter_grid();
                    self.clear_search();
                }
            } else if !self.search_on() {
                self.search.asking = Some(Asking::TurnOn);
                self.request_redraw();
            } else if !self.catalog.folders().is_empty() {
                self.enter_grid();
                self.search(text, SearchScope::Catalog);
            }
        }

        fn search(&mut self, text: &str, scope: SearchScope) {
            let text = text.trim();
            if !self.search_on() || self.mode == ViewMode::Loupe {
                return;
            }
            if text.is_empty() {
                self.clear_search();
                return;
            }
            self.submit_query(text.into(), scope);
            self.request_redraw();
        }

        fn submit_query(&mut self, text: String, scope: SearchScope) {
            let within = match (scope, self.playlist.as_ref()) {
                (SearchScope::Catalog, _) => Scope::Roots(self.catalog.folders().to_vec()),
                (SearchScope::Folder, Some(pl)) => Scope::Photos(pl.entries().to_vec()),
                (SearchScope::Folder, None) => return,
            };
            if self.search.query_pool.is_none() {
                self.search.query_pool = QueryPool::new();
            }
            let catalog_dir = self.catalog.at().path().to_path_buf();
            let model_dir = models_dir()
                .map(ModelStore::new)
                .filter(|m| m.is_ready(&SIGLIP2))
                .map(|m| m.dir(&SIGLIP2));
            let Some(pool) = self.search.query_pool.as_mut() else {
                self.set_status(StatusKind::Error, crate::i18n::t().search_failed.into());
                return;
            };
            if scope == SearchScope::Catalog {
                self.search.catalog_text = Some(text.clone());
            }
            self.search.last_query += 1;
            let id = self.search.last_query;
            pool.submit(QueryRequest {
                id,
                text: text.clone(),
                catalog_dir,
                model_dir,
                scope: within,
            });
            self.search.query = Some(Query {
                id,
                text,
                scope,
                running: true,
                found: self.search.query.take().and_then(|q| q.found),
            });
        }

        /// Search again for what is showing, now that more is indexed.
        pub(in crate::app) fn repeat_search(&mut self) {
            let query = self.search.query.as_ref();
            if let Some((text, scope)) = query.map(|q| (q.text.clone(), q.scope)) {
                self.submit_query(text, scope);
            }
        }

        /// Land a finished search. True while one is out. In the Loupe it
        /// waits, since a new order would move the photo on screen.
        fn pump_query(&mut self) -> bool {
            if self.mode == ViewMode::Loupe {
                return false;
            }
            let answers = self
                .search
                .query_pool
                .as_mut()
                .map(QueryPool::poll)
                .unwrap_or_default();
            for (id, answer) in answers {
                self.land_search(id, answer);
            }
            self.searching()
        }

        pub(in crate::app) fn land_search(
            &mut self,
            id: u64,
            answer: Result<crate::jobs::query::Matches, String>,
        ) {
            let Some(query) = self.search.query.as_mut().filter(|q| q.id == id) else {
                return;
            };
            match answer {
                Ok(m) => {
                    query.running = false;
                    let mut found = Found {
                        ranks: None,
                        unindexed: m.unindexed,
                        missing: m.missing,
                        unopened_months: m.unopened_months,
                    };
                    match query.scope {
                        SearchScope::Folder => {
                            found.ranks = Some(m.photos.into_iter().zip(0..).collect());
                            query.found = Some(found);
                            self.grid_scroll = Some(crate::app::results::GridScroll::Top);
                            self.recompute_visible();
                        }
                        SearchScope::Catalog => {
                            query.found = Some(found);
                            self.show_results(m.photos, m.folders);
                        }
                    }
                }
                Err(e) => {
                    eprintln!("[search] {e}");
                    self.clear_search();
                    self.set_status(StatusKind::Error, crate::i18n::t().search_failed.into());
                }
            }
            self.request_redraw();
        }

        /// Show the whole folder again, in the Grid's own order. A catalog
        /// search's page closes.
        pub(crate) fn clear_search(&mut self) {
            if self.search_text_in(SearchScope::Catalog).is_some() {
                self.forget_catalog_text();
            }
            if self.on_results() {
                self.leave_results();
                return;
            }
            if self.search.query.is_none() {
                return;
            }
            self.forget_search();
            self.recompute_visible();
            self.request_redraw();
        }

        /// End the search without touching the Grid, for a folder on its way
        /// out.
        pub(crate) fn forget_search(&mut self) {
            self.search.query = None;
            self.search.query_pool = None;
        }

        /// Empty the header's field.
        pub(in crate::app) fn forget_catalog_text(&mut self) {
            self.search.catalog_text = None;
        }

        /// What the field of `scope` searched for last. The header's keeps it
        /// after a folder opens, though its search is over.
        pub(crate) fn search_field_text(&self, scope: SearchScope) -> Option<&str> {
            match scope {
                SearchScope::Catalog => self.search.catalog_text.as_deref(),
                SearchScope::Folder => self.search_text_in(scope),
            }
        }

        /// Whether a search is out and the Grid waits for it.
        pub(crate) fn searching(&self) -> bool {
            self.mode != ViewMode::Loupe && self.search.query.as_ref().is_some_and(|q| q.running)
        }

        /// The query typed last, while its search is on.
        pub(crate) fn search_text(&self) -> Option<&str> {
            self.search.query.as_ref().map(|q| q.text.as_str())
        }

        /// The query typed last, while a search of `scope` is on.
        pub(crate) fn search_text_in(&self, scope: SearchScope) -> Option<&str> {
            let query = self.search.query.as_ref()?;
            (query.scope == scope).then_some(query.text.as_str())
        }

        /// Each match's place in the search the Grid shows.
        pub(crate) fn search_ranks(&self) -> Option<&HashMap<PathBuf, usize>> {
            self.search.query.as_ref()?.found.as_ref()?.ranks.as_ref()
        }

        /// The catalog folders the search shown could not look in.
        pub(crate) fn search_missing(&self) -> &[PathBuf] {
            self.search
                .query
                .as_ref()
                .and_then(|q| q.found.as_ref())
                .map_or(&[], |f| &f.missing)
        }

        /// How many months of Apple Photos had no files yet to search.
        pub(crate) fn search_unopened_months(&self) -> usize {
            self.search
                .query
                .as_ref()
                .and_then(|q| q.found.as_ref())
                .map_or(0, |f| f.unopened_months)
        }

        /// The photos the search shown could not look at.
        pub(crate) fn search_unindexed(&self) -> &[PathBuf] {
            self.search
                .query
                .as_ref()
                .and_then(|q| q.found.as_ref())
                .map_or(&[], |f| &f.unindexed)
        }

        pub(crate) fn index_unindexed(&mut self) {
            self.index_paths(self.search_unindexed().to_vec());
        }

        /// Read the index's labels for the photo on the Info page, when it is
        /// not the one read last.
        pub(in crate::app) fn sync_photo_labels(&mut self) {
            let shown = LABELS_OFFERED && self.search_on() && self.info_open();
            let Some(photo) = self.selected_path().filter(|_| shown) else {
                self.search.photo_labels = None;
                return;
            };
            if matches!(&self.search.photo_labels, Some((read, _)) if *read == photo) {
                return;
            }
            let labels = self.search_store().and_then(|s| match s.configs.labels {
                Some(config) => s
                    .index
                    .labels(&photo, photo_key(&photo), config)
                    .map_err(|e| e.to_string()),
                None => Ok(None),
            });
            let labels = labels.unwrap_or_else(|e| {
                eprintln!("[search] {}: {e}", photo.display());
                None
            });
            let labels = crate::search::keyword::sure_labels(&labels.unwrap_or_default());
            self.search.photo_labels = Some((photo, labels));
        }

        /// What macOS sees in the photo on the Info page, the surest first.
        /// Empty for one that is not indexed.
        pub(crate) fn photo_labels(&self) -> &[String] {
            self.search
                .photo_labels
                .as_ref()
                .map_or(&[], |(_, labels)| labels)
        }

        /// A search out for `text`, as `submit_query` leaves it, with no
        /// worker behind it.
        #[cfg(test)]
        pub(super) fn pretend_search(&mut self, text: &str) -> u64 {
            self.pretend_search_of(text, SearchScope::Folder)
        }

        #[cfg(test)]
        pub(in crate::app) fn pretend_search_of(&mut self, text: &str, scope: SearchScope) -> u64 {
            if scope == SearchScope::Catalog {
                self.search.catalog_text = Some(text.into());
            }
            self.search.last_query += 1;
            let id = self.search.last_query;
            self.search.query = Some(Query {
                id,
                text: text.into(),
                scope,
                running: true,
                found: self.search.query.take().and_then(|q| q.found),
            });
            id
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

    pub(crate) fn photo_labels(&self) -> &[String] {
        &[]
    }

    pub(crate) fn search_model_progress(&self) -> Option<(u64, u64)> {
        None
    }

    pub(crate) fn search_on(&self) -> bool {
        false
    }

    pub(crate) fn run_search(&mut self, _text: &str) {}

    pub(crate) fn clear_search(&mut self) {}

    pub(crate) fn forget_search(&mut self) {}

    pub(crate) fn searching(&self) -> bool {
        false
    }

    pub(crate) fn search_text(&self) -> Option<&str> {
        None
    }

    pub(crate) fn search_ranks(&self) -> Option<&HashMap<PathBuf, usize>> {
        None
    }

    pub(crate) fn search_unindexed(&self) -> &[PathBuf] {
        &[]
    }
}

#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests {
    use super::*;
    use crate::app::test_support::{folder_app, visible_names};
    use crate::jobs::query::Matches;

    fn found(paths: &[PathBuf], matches: &[usize]) -> Matches {
        Matches {
            photos: matches.iter().map(|&i| paths[i].clone()).collect(),
            ..Matches::default()
        }
    }

    // The App Store build has no search, and only macOS labels photos.
    #[cfg(target_os = "macos")]
    #[cfg(not(feature = "app-store"))]
    #[test]
    fn the_info_page_has_the_sure_labels_of_the_photo_it_shows() {
        use crate::jobs::index::{photo_key, Configs};
        use crate::persist::catalog::{Catalog, CatalogRef};
        use crate::search::store::SearchStore;
        let (mut app, dir, paths) = folder_app("photo-labels", 2);
        let home = crate::app::test_support::temp_folder("photo-labels-catalog");
        app.catalog = Catalog::create_at(
            CatalogRef::in_dir(&home, "test").unwrap(),
            vec![dir.clone()],
        )
        .unwrap();
        let mut store = SearchStore::open(app.catalog.at().path()).unwrap();
        let config = Configs::open(&store, false).unwrap().labels.unwrap();
        let labels = [("palm_tree", 0.9), ("sea", 0.5), ("art", 0.1)];
        let labels = labels.map(|(name, sure)| (name.to_string(), sure));
        let key = photo_key(&paths[0]).unwrap();
        store.put_labels(&paths[0], key, config, &labels).unwrap();

        app.select_single(0);
        app.sync_photo_labels();
        assert!(app.photo_labels().is_empty(), "the page is closed");
        app.side_page = SidePage::Info;
        app.sync_photo_labels();
        assert_eq!(app.photo_labels(), ["palm tree", "sea"]);
        app.select_single(1);
        app.sync_photo_labels();
        assert!(app.photo_labels().is_empty(), "not indexed");
        app.select_single(0);
        app.set_search_on(false);
        app.sync_photo_labels();
        assert!(app.photo_labels().is_empty(), "Search is off");
        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn a_search_shows_its_matches_best_first_and_clearing_restores_the_sort() {
        let (mut app, dir, paths) = folder_app("search-order", 4);
        app.reverse_sort();
        let id = app.pretend_search("a cat");
        assert_eq!(visible_names(&app).len(), 4, "nothing hides until it lands");
        app.land_search(id, Ok(found(&paths, &[2, 0, 3])));
        assert_eq!(visible_names(&app), ["2.jpg", "0.jpg", "3.jpg"]);
        app.clear_search();
        assert_eq!(visible_names(&app), ["3.jpg", "2.jpg", "1.jpg", "0.jpg"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_search_narrows_with_the_star_filter() {
        let (mut app, dir, paths) = folder_app("search-stars", 3);
        app.set_rating_of(paths[0].clone(), 5);
        app.set_rating_of(paths[1].clone(), 5);
        let id = app.pretend_search("a cat");
        app.land_search(id, Ok(found(&paths, &[2, 1])));
        app.set_filter(Some((crate::navigation::Cmp::Gte, 4)));
        assert_eq!(visible_names(&app), ["1.jpg"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_stack_shows_where_its_best_member_ranks() {
        let (mut app, dir, paths) = folder_app("search-stack", 4);
        app.selected = [0, 1].into();
        app.sel = Some(0);
        app.group_selected();
        let id = app.pretend_search("a cat");
        app.land_search(id, Ok(found(&paths, &[1, 3, 2])));
        assert_eq!(visible_names(&app), ["0.jpg", "3.jpg", "2.jpg"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_late_answer_to_a_replaced_or_cleared_search_is_dropped() {
        let (mut app, dir, paths) = folder_app("search-late", 3);
        let old = app.pretend_search("a cat");
        let new = app.pretend_search("a dog");
        app.land_search(old, Ok(found(&paths, &[0])));
        assert!(app.searching());
        assert_eq!(visible_names(&app).len(), 3);
        app.land_search(new, Ok(found(&paths, &[1])));
        assert_eq!(visible_names(&app), ["1.jpg"]);
        app.clear_search();
        app.land_search(new, Ok(found(&paths, &[1])));
        assert_eq!(visible_names(&app).len(), 3);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_failed_search_shows_the_folder_and_says_so() {
        let (mut app, dir, _) = folder_app("search-failed", 2);
        let id = app.pretend_search("a cat");
        app.land_search(id, Err("no memory".into()));
        assert_eq!(visible_names(&app).len(), 2);
        assert_eq!(app.search_text(), None);
        assert_eq!(app.status().map(|(kind, _)| kind), Some(StatusKind::Error));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_sort_stays_put_while_a_search_orders_the_grid() {
        let (mut app, dir, paths) = folder_app("search-sort", 3);
        let before = app.sort_order();
        let id = app.pretend_search("a cat");
        app.land_search(id, Ok(found(&paths, &[2, 1])));
        app.set_sort(GridSort::Rating);
        app.reverse_sort();
        assert_eq!(app.sort_order(), before);
        assert_eq!(visible_names(&app), ["2.jpg", "1.jpg"]);
        let _ = std::fs::remove_dir_all(dir);
    }
}
