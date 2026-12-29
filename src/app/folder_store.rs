use super::*;
use std::path::{Path, PathBuf};

use crate::develop::copy::{self, CopyItem, CopyItems};
use crate::develop::Adjustments;
use crate::navigation::{Cmp, FlagSet};
use crate::persist::folder_store::{GroupWriteRefused, Patch};
use crate::persist::groups::{Group, GroupId, GroupWrite};
use crate::sidecar::Flag;
use crate::ui;

/// The Copy Settings items chosen last, as `CopyItems::to_pref`. The key
/// predates items, and `from_pref` still reads the sections it once held.
const COPY_ITEMS_PREF: &str = "copy-sections";

/// What Copy put on the in-app clipboard.
#[derive(Clone)]
pub(super) struct CopiedSettings {
    pub(super) path: PathBuf,
    /// The photo's whole edit; Paste takes `items` of it.
    pub(super) adj: Adjustments,
    /// The photo's masks, which Paste lays down when `items` has them.
    pub(super) masks: Vec<crate::develop::Mask>,
    /// The photo's spot heals, which Paste lays down when `items` has them.
    pub(super) touchups: Vec<crate::develop::TouchUp>,
    pub(super) items: CopyItems,
}

/// What a background sidecar load read.
pub(crate) enum Loaded {
    /// A folder's sidecars.
    Folder(PathBuf, crate::persist::folder_store::SidecarLoad),
    /// Those of a search's photos.
    #[cfg(not(target_arch = "wasm32"))]
    Results(Vec<PathBuf>, crate::persist::folder_store::RecordLoad),
}

pub(super) struct FolderStoreLoad {
    /// Token of the background sidecar scan in flight, if any. Cleared only
    /// when the result with the matching token lands. A token is needed
    /// because fast A to B to A navigation runs two loads for A, and the first
    /// one landing must not clear the second.
    pending: Option<u64>,
    /// One per `request_folder_store_load` call.
    token: u64,
    tx: Sender<FolderStoreLoadResult>,
    rx: Receiver<FolderStoreLoadResult>,
}

impl FolderStoreLoad {
    pub(super) fn new() -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        Self {
            pending: None,
            token: 0,
            tx,
            rx,
        }
    }
}

impl App {
    /// Whether the folder's sidecars are still loading.
    pub(super) fn folder_store_loading(&self) -> bool {
        self.folder_store_load.pending.is_some()
    }

    /// Makes the App act as if its folder's sidecars were still loading.
    #[cfg(test)]
    pub(super) fn pretend_folder_store_loading(&mut self) {
        self.folder_store_load.pending = Some(1);
    }

    /// Swaps in `playlist`'s folder's derived-signal cache and copies what it
    /// holds into the two maps the culling signals live in, so a folder
    /// visited before starts with its capture times and face analyses
    /// already known.
    ///
    /// Seeding those maps is the whole integration. `request_face_quality`
    /// skips any photo already in `face_quality`, so a warm folder submits no
    /// Vision work without it changing.
    ///
    /// On native the swap runs on its own thread. Checking an entry against
    /// its file is one `stat`, a folder of thousands of photos on a network
    /// volume takes seconds of them, and writing out the outgoing folder's
    /// cache can block on a stuck volume too. Until `poll_signal_load` lands
    /// the result, `signals` is a detached cache that keeps whatever the
    /// workers record in the meantime, and `request_face_quality` holds its
    /// Vision work so a warm folder is not analysed twice. A quit in that
    /// window loses the outgoing folder's unwritten signals, which costs a
    /// recompute and nothing else.
    ///
    /// A search's photos have no one folder, so nothing is kept for them.
    pub(super) fn adopt_signal_cache(&mut self, playlist: &Playlist) {
        let Some(dir) = playlist.dir() else {
            #[cfg(not(target_arch = "wasm32"))]
            {
                self.signal_load_rx = None;
                let old = std::mem::replace(
                    &mut self.signals,
                    crate::persist::signalcache::SignalCache::empty(),
                );
                // Its last write can block on a stuck volume.
                let spawned = std::thread::Builder::new()
                    .name("signalcache-drop".into())
                    .spawn(move || drop(old));
                if let Err(e) = spawned {
                    eprintln!("[lightphotos] could not start a thread: {e}");
                }
            }
            return;
        };
        // The maps are keyed by full path and never cleared, so a folder
        // already adopted this session has nothing new to seed.
        if self.signals.dir() == Some(dir) {
            return;
        }

        #[cfg(target_arch = "wasm32")]
        {
            // Nothing persists on wasm, so there is no file to read.
            self.signals = crate::persist::signalcache::SignalCache::load(dir);
        }

        #[cfg(not(target_arch = "wasm32"))]
        {
            let old = std::mem::replace(
                &mut self.signals,
                crate::persist::signalcache::SignalCache::detached(dir),
            );
            // Nothing is written into the new folder until its lock lands.
            self.signals.set_read_only(true);
            let (tx, rx) = std::sync::mpsc::channel();
            let dir = dir.to_path_buf();
            let entries = playlist.entries().to_vec();
            let spawned = std::thread::Builder::new()
                .name("signalcache-load".into())
                .spawn(move || {
                    // Before the load, so a folder left and re-entered reads
                    // what it just wrote.
                    drop(old);
                    let cache = crate::persist::signalcache::SignalCache::load(&dir);
                    let seeds = entries
                        .into_iter()
                        .filter_map(|p| cache.get(&p).copied().map(|s| (p, s)))
                        .collect();
                    // A later folder switch drops the receiver, and this
                    // result with it.
                    let _ = tx.send((cache, seeds));
                });
            // Without a thread the detached cache stays, so this folder's
            // signals are computed but never persisted, like a read-only one.
            self.signal_load_rx = spawned.is_ok().then_some(rx);
        }
    }

    /// Installs the loaded signal cache and seeds the maps from it. Returns
    /// true while the load is still in flight.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn poll_signal_load(&mut self) -> bool {
        let Some(rx) = &self.signal_load_rx else {
            return false;
        };
        let (mut cache, seeds) = match rx.try_recv() {
            Ok(loaded) => loaded,
            Err(std::sync::mpsc::TryRecvError::Empty) => return true,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.signal_load_rx = None;
                return false;
            }
        };
        self.signal_load_rx = None;
        let recorded = std::mem::replace(
            &mut self.signals,
            crate::persist::signalcache::SignalCache::empty(),
        );
        cache.absorb(recorded);
        self.signals = cache;
        self.sync_read_only_derived();

        // A value computed during the load is at least as fresh as the file's.
        for (p, s) in seeds {
            if let Some(capture) = s.capture {
                self.capture_times
                    .entry(p.clone())
                    .or_insert(capture.to_system_time());
            }
            if let Some(q) = s.faces {
                self.faces.seed(p, q);
            }
        }
        if self.eyes_filter_on() || self.sort_order().key == GridSort::Time {
            self.recompute_visible();
        }
        self.request_redraw();
        false
    }

    /// Points the folder store at `dir` and reads its sidecars in the background.
    /// `switch_dir` clears the cache first, so the old folder's ratings never
    /// show for the new one. `poll_folder_store_load` folds in the result.
    pub(super) fn request_folder_store_load(&mut self, dir: &Path, has_photos: bool) {
        let mark = self.folder_store.switch_dir(dir, has_photos);
        // Nothing derived is written for the folder until its visit is
        // decided, and never in a read-only one.
        self.sync_read_only_derived();
        self.folder_store_load.token += 1;
        let token = self.folder_store_load.token;
        let dir = dir.to_path_buf();
        let tx = self.folder_store_load.tx.clone();

        #[cfg(not(target_arch = "wasm32"))]
        {
            let for_thread = dir.clone();
            // Only a visit decided writable at open sweeps: an undecided one
            // may turn out read-only, with the other program writing the
            // files a sweep would take. The thread only reads and sweeps; the
            // lock is the UI thread's. See docs/design/folder-lock.md §4.
            let sweep = self.folder_store.may_sweep();
            let spawned = std::thread::Builder::new()
                .name("folder-store-load".into())
                .spawn(move || {
                    let loaded = crate::persist::folder_store::load_sidecars(&for_thread);
                    let named: HashMap<std::ffi::OsString, crate::develop::Detections> = loaded
                        .images
                        .iter()
                        .filter(|(_, r)| !r.detections.is_empty())
                        .map(|(name, r)| (name.clone(), r.detections.clone()))
                        .collect();
                    let fills: HashMap<std::ffi::OsString, crate::sidecar::FillList> = loaded
                        .images
                        .iter()
                        .filter(|(_, r)| !r.fills.is_empty())
                        .map(|(name, r)| (name.clone(), r.fills.clone()))
                        .collect();
                    let _ = tx.send((token, mark, Loaded::Folder(for_thread.clone(), loaded)));
                    // Sweep after sending, because the UI waits on the folder store
                    // and nothing waits on the sweeps. Not in a read-only folder:
                    // the other program may be writing the files swept.
                    if sweep {
                        crate::jobs::thumbnail::sweep_orphans(&for_thread);
                        crate::develop::coverage::sweep_orphans(&for_thread, |photo, id| {
                            named.get(photo).is_some_and(|d| d.names(id))
                        });
                        // Every variant a fill lists, chosen or not, keeps its
                        // file; dropping a variant from the fill frees it. A
                        // fill this build couldn't parse but kept (a later
                        // build's) still protects the files it names.
                        crate::develop::fill::sweep_orphans(&for_thread, |photo, id| {
                            fills.get(photo).is_some_and(|f| f.references(id))
                        });
                    }
                });
            match spawned {
                Ok(_) => self.folder_store_load.pending = Some(token),
                Err(e) => {
                    // Nothing of the folder's sidecars is known, so nothing
                    // in it is saved.
                    self.folder_store.fail_open();
                    self.sync_read_only_derived();
                    // The folder store stays empty, so tell the user. Keep the load
                    // marked pending on purpose: export refuses to run while a
                    // load is pending, which stops it exporting without the
                    // user's edits. Switching folders again retries.
                    self.folder_store
                        .note_persist_error(format!("could not load {}: {e}", dir.display()));
                    self.folder_store.abandon_load(mark);
                    self.folder_store_load.pending = Some(token);
                }
            }
        }

        // wasm32 has no threads and File System Access is async, so the load
        // runs as a `spawn_local` task that sends on the same channel.
        //
        // Look the handle up by `dir` so the load and the thumbnail sweep can
        // never target a different folder. No handle means nothing to load.
        #[cfg(target_arch = "wasm32")]
        match self.web.dir_handle(&dir) {
            Some(handle) => {
                let for_task = dir.clone();
                // Photos still in this folder, with their handles. The sweep
                // deletes cached thumbnails for any other name.
                let live: std::collections::HashMap<
                    std::ffi::OsString,
                    web_sys::FileSystemFileHandle,
                > = self
                    .web
                    .file_handles()
                    .iter()
                    .filter(|(p, _)| p.parent() == Some(dir.as_path()))
                    .filter_map(|(p, h)| p.file_name().map(|n| (n.to_os_string(), h.clone())))
                    .collect();
                let reads = self.web.read_inflight();
                wasm_bindgen_futures::spawn_local(async move {
                    let loaded = crate::web::web_folder_store_fs::load_sidecars(&handle).await;
                    let _ = tx.send((token, mark, Loaded::Folder(for_task, loaded)));
                    crate::web::web_thumb_cache::sweep_orphans(&handle, &live, reads).await;
                });
                self.folder_store_load.pending = Some(token);
            }
            None => {
                // No access to the folder: a decided, read-only visit that
                // says so, not one opening for ever.
                self.folder_store.fail_open();
                self.folder_store.abandon_load(mark);
                self.folder_store_load.pending = None;
            }
        }
    }

    /// Points the folder store at a search's photos, which lie in `folders`,
    /// and reads their sidecars in the background, as for a folder.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn request_results_load(
        &mut self,
        playlist: &Playlist,
        folders: HashSet<crate::sidecar::FolderKey>,
    ) {
        let mark = self.folder_store.show_results(folders);
        self.sync_read_only_derived();
        self.folder_store_load.token += 1;
        let token = self.folder_store_load.token;
        // A load that can't start stays pending, as for a folder: the photos
        // take no marks and don't export without their edits.
        self.folder_store_load.pending = Some(token);
        let tx = self.folder_store_load.tx.clone();
        let photos = playlist.entries().to_vec();
        let spawned = std::thread::Builder::new()
            .name("results-load".into())
            .spawn(move || {
                let loaded = crate::persist::folder_store::load_records(&photos);
                let _ = tx.send((token, mark, Loaded::Results(photos, loaded)));
            });
        if let Err(e) = spawned {
            self.folder_store
                .note_persist_error(format!("could not load the photos' edits: {e}"));
            self.folder_store.abandon_load(mark);
        }
    }

    /// Applies finished folder store loads and refreshes the ratings and edits
    /// mirrors for the photos on show. Returns true while a load is still pending.
    pub(crate) fn poll_folder_store_load(&mut self) -> bool {
        while let Ok((token, mark, loaded)) = self.folder_store_load.rx.try_recv() {
            // After A, B, A navigation two loads for A can be in flight, and
            // only the latest clears pending.
            let latest = self.folder_store_load.pending == Some(token);
            if latest {
                self.folder_store_load.pending = None;
            }
            let here = match loaded {
                Loaded::Folder(dir, loaded) => {
                    let photos = match &self.playlist {
                        Some(p) if p.dir() == Some(dir.as_path()) => p.entries(),
                        _ => &[],
                    };
                    self.folder_store.apply_loaded(&dir, mark, loaded, photos);
                    self.open_dir() == Some(dir.as_path())
                }
                #[cfg(not(target_arch = "wasm32"))]
                Loaded::Results(photos, loaded) => {
                    self.folder_store
                        .apply_results(mark, &photos, loaded, latest);
                    latest
                }
            };
            // Take and restore the playlist, because `reconcile_folder_store_mirrors`
            // needs `&mut self` while reading it.
            if let Some(playlist) = self.playlist.take() {
                if here {
                    self.reconcile_folder_store_mirrors(&playlist);
                }
                self.playlist = Some(playlist);
                if here {
                    self.recompute_visible();
                    self.resync_loupe_selection();
                    #[cfg(not(target_arch = "wasm32"))]
                    if latest {
                        self.finish_return();
                    }
                    self.request_redraw();
                }
            }
        }
        if self.folder_store_load.pending.is_none() {
            if let Some(paths) = self.autotone.take_deferred() {
                self.enqueue_auto_tone(paths);
            }
        }
        self.folder_store_load.pending.is_some()
    }

    /// Makes the app's ratings, edits, touchups, and rotations for `playlist`
    /// match the loaded folder store, removing values its sidecars no longer have.
    fn reconcile_folder_store_mirrors(&mut self, playlist: &Playlist) {
        // A drag in progress lives only in `edits`; write it before the
        // folder store overwrites it.
        self.save_edit();
        for p in playlist.entries() {
            self.reconcile_photo(p);
        }
    }

    /// Copy `p`'s record from the folder store into the mirrors.
    fn reconcile_photo(&mut self, p: &PathBuf) {
        match self.folder_store.get(p) {
            Some(stars) => self.ratings.insert(p.clone(), stars),
            None => self.ratings.remove(p),
        };
        let adj = self.folder_store.adjustments(p);
        if adj.is_identity() {
            self.edits.remove(p);
        } else {
            self.edits.insert(p.clone(), adj);
        }
        let touchups = self.folder_store.touchups(p);
        if touchups.is_empty() {
            self.touchups.remove(p);
        } else {
            self.touchups.insert(p.clone(), touchups);
        }
        let masks = self.folder_store.masks(p);
        if masks.is_empty() {
            self.masks.remove(p);
        } else {
            self.masks.insert(p.clone(), masks);
        }
        let detections = self.folder_store.detections(p);
        if detections.is_empty() {
            self.detections.remove(p);
        } else {
            self.detections.insert(p.clone(), detections);
        }
        match self.folder_store.rotation(p) {
            0 => self.rotations.remove(p),
            rot => self.rotations.insert(p.clone(), rot),
        };
    }

    /// Whether the photos on show take no edit from the user now: their
    /// folder is read-only for this visit, because another program held it
    /// when it opened, or its visit is still undecided (`Opening`), or they
    /// are a search's. Every edit control but the marks' reads this.
    pub(crate) fn read_only(&self) -> bool {
        self.edit_refused_text().is_some()
    }

    /// Whether an edit goes ahead now: `marks` for one that only changes
    /// stars, flags or labels.
    pub(super) fn takes(&self, marks: bool) -> bool {
        if marks {
            self.can_mark()
        } else {
            !self.read_only()
        }
    }

    /// Tell the derived-file writers which folders are read-only: the
    /// coverage store and the thumbnail cache, per folder, and the signal
    /// cache, which is the folder showing's (off while it opens, too).
    pub(super) fn sync_read_only_derived(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let folders = self.folder_store.read_only_folders();
            self.coverage.set_read_only(folders.clone());
            if let Some(loader) = self.loader.as_ref() {
                loader.set_read_only(folders);
            }
            self.signals
                .set_read_only(self.folder_store.derived_quiet());
        }
    }

    /// The open folder's read-only reason, in the UI's language.
    pub(crate) fn folder_read_only_text(&self) -> Option<String> {
        self.folder_store.read_only().map(|by| by.read_only_text())
    }

    /// Why a user edit is refused right now, in the UI's language, or `None`
    /// when edits are allowed: the photos are a search's, their folder is
    /// read-only, or its visit is still undecided (`Opening`) so the store
    /// would drop the write. The keyboard gate and the command dispatcher
    /// both read this so they cannot drift.
    pub(super) fn edit_refused_text(&self) -> Option<String> {
        self.job_refused_text().or_else(|| {
            self.folder_store
                .opening()
                .then(|| crate::i18n::t().folder_opening.to_string())
        })
    }

    /// Why no job that edits photos starts now, however long it could wait.
    pub(super) fn job_refused_text(&self) -> Option<String> {
        if self.on_results() {
            return Some(crate::i18n::t().results_no_edit.to_string());
        }
        self.folder_read_only_text()
    }

    /// Refuse a job that would write the open folder while it is read-only,
    /// saying why. True when refused. A folder still opening is not
    /// refused: the job goes ahead or defers as it would while the folder
    /// loads, and a result for a photo the folder store can't take an edit
    /// for yet is parked until the app holds the folder's lock
    /// (`save_patch`, docs/design/folder-lock.md rule 5).
    pub(super) fn refuse_if_read_only(&mut self) -> bool {
        let Some(why) = self.job_refused_text() else {
            return false;
        };
        self.set_status(StatusKind::Error, why);
        self.request_redraw();
        true
    }

    /// Say why an edit the user made with a control that is off was
    /// dropped: the folder is read-only, or still opening. `marks` is as for
    /// [`takes`](Self::takes).
    pub(super) fn refuse_edit(&mut self, marks: bool) {
        let why = if marks {
            self.mark_refused_text()
        } else {
            self.edit_refused_text()
        };
        let Some(why) = why else {
            return;
        };
        self.set_status(StatusKind::Error, why);
        self.request_redraw();
    }

    /// Once a frame: retire sidecar writes, decide an `Opening` visit,
    /// tell the derived-file writers when the visit changed, and put back
    /// the app's copies of refused edits.
    pub(crate) fn pump_folder_store(&mut self) {
        self.folder_store.pump();
        #[cfg(not(target_arch = "wasm32"))]
        if self.folder_store.take_visit_changed() {
            self.sync_read_only_derived();
            self.request_redraw();
        }
        self.revert_refused_edits();
    }

    /// Put back the app's copies of the photos whose edit the folder store
    /// refused, and say why. In a read-only folder the edit controls are
    /// off, so only a job result from before the visit gets this far; a
    /// search's photo finds out who holds its folder when it is marked.
    ///
    /// Gives the reason when a mark was refused for its folder's holder.
    pub(crate) fn revert_refused_edits(&mut self) -> Option<String> {
        let refused = self.folder_store.take_refused();
        if refused.is_empty() {
            return None;
        }
        for p in &refused {
            self.reconcile_photo(p);
            if self.shown.path() == Some(p.as_path()) {
                self.push_adjustments();
                self.hist.invalidate();
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(by) = self.folder_store.take_refused_by() {
            self.recompute_visible();
            self.resync_loupe_selection();
            let why = by.read_only_text();
            self.set_status(StatusKind::Error, why.clone());
            self.request_redraw();
            return Some(why);
        }
        self.refuse_if_read_only();
        None
    }

    /// Whether a rating or flag goes to `action_paths` rather than the one
    /// selected photo: a multi-selection, or any Compare picks.
    pub(super) fn marks_action_paths(&self) -> bool {
        self.action_count() > 1 || !self.group_picks().is_empty()
    }

    /// Rates the selected photo, or every photo `action_paths` names when
    /// `marks_action_paths`, with no confirmation (0 clears, above
    /// `MAX_RATING` is ignored). Under a filter the photo may drop out of
    /// view, and the loupe then follows the cursor to a neighbor.
    pub(super) fn set_rating(&mut self, stars: u8) {
        if self.marks_action_paths() {
            if stars <= crate::sidecar::MAX_RATING {
                self.apply_rating_to_selection(stars);
            }
        } else if let Some(path) = self.selected_path() {
            self.set_rating_of(path, stars);
        }
    }

    /// Rates `path`, as `set_rating` does the selected photo.
    pub(super) fn set_rating_of(&mut self, path: PathBuf, stars: u8) {
        if stars > crate::sidecar::MAX_RATING {
            return;
        }
        #[cfg(target_arch = "wasm32")]
        if self.rating_of(&path) != stars {
            crate::web::analytics::event("photo_rated");
        }
        self.put_rating(&path, stars);
        if self.filter.is_some() {
            self.refilter_after_folder_store_change();
            self.resync_loupe_selection();
        }
        self.history.seal();
        self.request_redraw();
    }

    /// The one writer of a photo's rating for an edit: records the rating it
    /// replaces for Undo, then stores the new one.
    fn put_rating(&mut self, path: &Path, stars: u8) {
        if !self.folder_store.takes_mark(path) {
            return;
        }
        let before = self.rating_of(path);
        if before != stars {
            self.history.note_rating(path, before);
        }
        self.store_rating(path, stars);
    }

    /// Stores `stars` (0 clears) as `path`'s rating in the mirror and the
    /// folder store. No undo record.
    pub(super) fn store_rating(&mut self, path: &Path, stars: u8) {
        if stars == 0 {
            self.ratings.remove(path);
        } else {
            self.ratings.insert(path.to_path_buf(), stars);
        }
        self.folder_store.set(path, stars);
    }

    /// Flags the selected photo, or the photos `set_rating` would rate, with
    /// no confirmation (`None` clears). Under a flag filter the photo may
    /// drop out of view, as under a star filter.
    pub(super) fn set_flag(&mut self, flag: Option<Flag>) {
        if self.marks_action_paths() {
            self.apply_flag_to_selection(flag);
        } else if let Some(path) = self.selected_path() {
            self.set_flag_of(path, flag);
        }
    }

    /// Flags `path`, as `set_flag` does the selected photo.
    pub(super) fn set_flag_of(&mut self, path: PathBuf, flag: Option<Flag>) {
        self.put_flag(&path, flag);
        self.after_flag_change();
        self.history.seal();
    }

    /// The one writer of a photo's flag for an edit: records the flag it
    /// replaces for Undo, then stores the new one.
    pub(super) fn put_flag(&mut self, path: &Path, flag: Option<Flag>) {
        if !self.folder_store.takes_mark(path) {
            return;
        }
        let before = self.folder_store.flag(path);
        if before != flag {
            self.history.note_flag(path, before);
        }
        self.folder_store.set_flag(path, flag);
    }

    pub(super) fn after_flag_change(&mut self) {
        if self.flag_filter.hides_any() {
            self.refilter_after_folder_store_change();
            self.resync_loupe_selection();
        }
        self.request_redraw();
    }

    pub(super) fn flag_of(&self, path: &Path) -> Option<Flag> {
        self.folder_store.flag(path)
    }

    pub(super) fn apply_group_writes(&mut self, writes: Vec<GroupWrite>) -> bool {
        if !self.store_group_writes(writes) {
            return false;
        }
        self.after_group_writes();
        self.history.seal();
        true
    }

    /// Re-lays out the grid after group writes. A caller applying many with
    /// [`store_group_writes`](Self::store_group_writes) calls this once.
    pub(super) fn after_group_writes(&mut self) {
        self.recompute_visible();
        self.resync_loupe_selection();
        self.request_redraw();
    }

    /// [`apply_group_writes`](Self::apply_group_writes) without the grid
    /// re-layout.
    pub(super) fn store_group_writes(&mut self, writes: Vec<GroupWrite>) -> bool {
        // Every group a write changes, as it stands now, for Undo: the groups
        // written, and the ones a new group takes members from.
        let before: Vec<_> = self.folder_store.groups().map_or_else(Vec::new, |groups| {
            let mut ids: Vec<&GroupId> = Vec::new();
            for write in &writes {
                let (id, taken) = match write {
                    GroupWrite::Put(id, group) => (id, group.members()),
                    GroupWrite::Delete(id) => (id, &[][..]),
                };
                ids.push(id);
                ids.extend(taken.iter().filter_map(|m| groups.group_of(m)));
            }
            ids.sort();
            ids.dedup();
            ids.into_iter()
                .map(|id| (id.clone(), groups.get(id).cloned()))
                .collect()
        });
        if !self.write_groups(writes) {
            return false;
        }
        for (id, group) in &before {
            self.history.note_group(id, group.as_ref());
        }
        true
    }

    /// Sends `writes` to the folder store, and says why when it refuses. No
    /// undo record.
    pub(super) fn write_groups(&mut self, writes: Vec<GroupWrite>) -> bool {
        match self.folder_store.apply_group_writes(writes) {
            Ok(()) => true,
            Err(e) => {
                eprintln!("[lightphotos] group change refused: {e}");
                let t = crate::i18n::t();
                let msg = match e {
                    GroupWriteRefused::NoFolder | GroupWriteRefused::LoadPending => {
                        t.group_refused_loading.to_string()
                    }
                    GroupWriteRefused::ReadOnly(by) => by.read_only_text(),
                };
                self.set_status(StatusKind::Error, msg);
                self.request_redraw();
                false
            }
        }
    }

    /// Make the photo at `path` its group's representative and move the
    /// cursor to it, so the Loupe shows it and the grid cell takes its
    /// thumbnail. Nothing for a photo in no group.
    pub(super) fn set_group_rep(&mut self, path: &std::path::Path) {
        let Some(name) = path.file_name() else {
            return;
        };
        let Some(groups) = self.folder_store.groups() else {
            return;
        };
        let Some(id) = groups.group_of(name) else {
            return;
        };
        let writes = groups.set_rep(id, &name.to_os_string());
        if writes.is_empty() || !self.apply_group_writes(writes) {
            return;
        }
        let cell = self
            .playlist
            .as_ref()
            .and_then(|pl| pl.index_of(name))
            .and_then(|i| self.place_of(i).cell());
        if let Some(pos) = cell {
            self.select_single(pos);
            self.resync_loupe_selection();
        }
    }

    fn cell_name(&self, pos: usize) -> Option<std::ffi::OsString> {
        let idx = *self.visible.get(pos)?;
        let path = self.playlist.as_ref()?.entry(idx)?;
        path.file_name().map(std::ffi::OsStr::to_os_string)
    }

    /// Groups two or more selected single photos. A selection holding a
    /// group does nothing; ungroup it first.
    pub(super) fn group_selected(&mut self) {
        if !self.group_available() {
            return;
        }
        let cells = self.selected_cells();
        let t = crate::i18n::t();
        let Some(groups) = self.folder_store.groups() else {
            self.set_status(StatusKind::Error, t.group_refused_loading.to_string());
            self.request_redraw();
            return;
        };
        // No representative until one is chosen in Compare.
        let members = cells.iter().filter_map(|&p| self.cell_name(p)).collect();
        let Some(group) = Group::new(members, None) else {
            self.set_status(StatusKind::Error, t.group_name_unsaveable.to_string());
            self.request_redraw();
            return;
        };
        let writes = groups.create(group, web_time::SystemTime::now());
        self.apply_group_writes(writes);
    }

    pub(super) fn ungroup_selected(&mut self) {
        let cells = self.selected_cells();
        let cursor_stack = self
            .sel
            .filter(|s| cells.contains(s) && self.group_at(*s).is_some())
            .or_else(|| cells.iter().copied().find(|&p| self.group_at(p).is_some()));
        let cursor_cover = cursor_stack
            .and_then(|p| self.group_at(p))
            .map(|(_, g)| g.cover().to_os_string());
        let targets = self.selected_groups();
        let Some(groups) = self.folder_store.groups() else {
            return;
        };
        let writes: Vec<GroupWrite> = targets
            .iter()
            .flat_map(|(id, _)| groups.dissolve(id))
            .collect();
        if targets.is_empty() || !self.apply_group_writes(writes) {
            return;
        }
        let Some(pl) = self.playlist.as_ref() else {
            return;
        };
        let place =
            |name: &std::ffi::OsStr| pl.index_of(name).and_then(|i| self.place_of(i).cell());
        let freed: Vec<usize> = targets
            .iter()
            .flat_map(|(_, g)| g.members())
            .filter_map(|m| place(m))
            .collect();
        let cursor = cursor_cover.as_deref().and_then(place);
        self.selected.extend(freed);
        if cursor.is_some() {
            self.sel = cursor;
            self.anchor = cursor;
        }
        self.request_redraw();
    }

    /// Gives `label` to the selected photo, or to the photos `set_rating`
    /// would rate, or clears it when every one of them has it already.
    pub(super) fn toggle_label(&mut self, label: crate::sidecar::ColorLabel) {
        let paths = if self.marks_action_paths() {
            self.action_paths()
        } else {
            self.selected_path().into_iter().collect()
        };
        if paths.is_empty() {
            return;
        }
        self.set_label_of(&paths, label, None);
    }

    /// A digit key's rating. With `advance` (Shift held) it then moves on to
    /// the next photo, as Lightroom's Shift+digit does, unless it rated a
    /// multi-selection or the rating filtered the photo out of view, which
    /// already moved the cursor.
    pub(super) fn rate_key(&mut self, stars: u8, advance: bool) {
        let one = !self.marks_action_paths();
        let before = self.selected_path();
        self.set_rating(stars);
        if advance && one && self.selected_path() == before {
            // Not `nav_arrow`: with Develop focused, Right adjusts a slider.
            match self.mode {
                ViewMode::Loupe => self.step_loupe(true),
                ViewMode::Grid => self.move_grid(1, 0),
            }
        }
    }

    /// Lightroom's backquote: Pick, or Unflag when every photo it applies to
    /// is already picked.
    pub(super) fn toggle_pick(&mut self) {
        let picked =
            self.selection_flag_coverage(Some(Flag::Pick)) == crate::app::FlagCoverage::All;
        self.set_flag((!picked).then_some(Flag::Pick));
    }

    /// In the loupe, loads the selected photo if a filter recompute moved the
    /// cursor off the one shown.
    pub(super) fn resync_loupe_selection(&mut self) {
        if self.mode != ViewMode::Loupe {
            return;
        }
        if self.want != self.selected_path() {
            self.load_selected();
            self.request_neighbors();
        }
    }

    /// The pending bulk action and its confirm-modal text, or `None` when no
    /// bulk confirmation is open. Trashing the Compare pane's picks reads as
    /// a bulk Delete of them.
    pub(crate) fn pending_bulk_prompt(&self) -> Option<(ui::BulkKind, String)> {
        let t = crate::i18n::t();
        let kind = match self.pending_confirm {
            Some(PendingConfirm::Bulk(kind)) => kind,
            Some(PendingConfirm::DeletePicks) => {
                let prompt = (t.confirm_delete)(self.group_picks().len());
                return Some((ui::BulkKind::Delete, prompt));
            }
            _ => return None,
        };
        let n = self.action_count();
        let prompt = match kind {
            ui::BulkKind::ApplySettings => (t.confirm_apply_settings)(n),
            ui::BulkKind::AutoTone => (t.confirm_auto_tone)(n),
            ui::BulkKind::AutoToneAll => (t.confirm_auto_tone)(self.all_member_paths().len()),
            ui::BulkKind::Delete => match self.selected_groups().len() {
                0 => (t.confirm_delete)(self.selected_member_paths().len()),
                groups => (t.confirm_delete_groups)(self.selected_member_paths().len(), groups),
            },
            // Its own dialog: `modals::send_to_photos_modal`.
            ui::BulkKind::SendToPhotos => return None,
        };
        Some((kind, prompt))
    }

    pub(super) fn confirm_open(&self) -> bool {
        self.pending_confirm.is_some()
    }

    pub(super) fn confirm_pending(&mut self) {
        if matches!(
            self.pending_confirm,
            Some(PendingConfirm::DeleteGroup { focus: None })
        ) || (self.pending_confirm == Some(PendingConfirm::Bulk(ui::BulkKind::SendToPhotos))
            && !self.send_ready())
        {
            return;
        }
        match self.pending_confirm.take() {
            Some(PendingConfirm::Bulk(kind)) => self.run_bulk(kind),
            Some(PendingConfirm::DeletePreset(id)) => self.delete_preset(id),
            Some(PendingConfirm::DeletePicks) => self.delete_group_picks(),
            Some(PendingConfirm::DeleteGroup { focus }) => match focus {
                None | Some(ui::Role::Cancel) => {}
                Some(ui::Role::Primary) => self.remove_selected_groups(),
                Some(ui::Role::Danger) => self.trash_selected_groups(),
            },
            None => {}
        }
        self.request_redraw();
    }

    pub(super) fn cancel_pending(&mut self) {
        self.pending_confirm = None;
        self.request_redraw();
    }

    /// Whether Delete here deletes from Apple Photos, which has no Trash:
    /// macOS asks the user itself, each time, so the app does not.
    pub(crate) fn deletes_from_photos(&self) -> bool {
        self.send_to_photos_offered()
    }

    pub(crate) fn delete_available(&self) -> bool {
        !self.bulk_delete_running() && self.folder_store_load.pending.is_none()
    }

    fn bulk_available(&self) -> bool {
        self.action_count() > 0
    }

    /// Opens the confirm modal for `kind` when something is selected. A delete
    /// from Apple Photos starts at once, because macOS asks.
    pub(super) fn request_bulk(&mut self, kind: ui::BulkKind) {
        if kind == ui::BulkKind::Delete && !self.delete_available() {
            return;
        }
        if kind == ui::BulkKind::SendToPhotos {
            self.request_send_to_photos();
            return;
        }
        let available = match kind {
            ui::BulkKind::AutoToneAll => !self.visible.is_empty(),
            _ => self.bulk_available(),
        };
        if available && kind == ui::BulkKind::Delete && self.deletes_from_photos() {
            self.delete_selection();
        } else if available {
            self.pending_confirm = Some(PendingConfirm::Bulk(kind));
            self.request_redraw();
        }
    }

    pub(crate) fn request_delete_group(&mut self) {
        if self.delete_available() && self.selection_has_group() {
            self.pending_confirm = Some(PendingConfirm::DeleteGroup { focus: None });
            self.request_redraw();
        }
    }

    pub(crate) fn pending_group_delete(&self) -> Option<(usize, usize)> {
        if !matches!(
            self.pending_confirm,
            Some(PendingConfirm::DeleteGroup { .. })
        ) {
            return None;
        }
        let groups = self.selected_groups();
        let photos = groups
            .iter()
            .map(|(_, g)| self.present_member_paths(g).len())
            .sum();
        Some((photos, groups.len()))
    }

    pub(crate) fn group_delete_focus(&self) -> Option<ui::Role> {
        match self.pending_confirm {
            Some(PendingConfirm::DeleteGroup { focus }) => focus,
            _ => None,
        }
    }

    pub(super) fn step_group_delete_focus(&mut self, back: bool) {
        let Some(PendingConfirm::DeleteGroup { focus }) = &mut self.pending_confirm else {
            return;
        };
        let order = ui::delete_group_tab_order();
        let n = order.len();
        let next = match focus.and_then(|f| order.iter().position(|&r| r == f)) {
            None if back => n - 1,
            None => 0,
            Some(i) if back => (i + n - 1) % n,
            Some(i) => (i + 1) % n,
        };
        *focus = Some(order[next]);
        self.request_redraw();
    }

    pub(super) fn remove_selected_groups(&mut self) {
        self.cancel_pending();
        self.ungroup_selected();
    }

    pub(super) fn trash_selected_groups(&mut self) {
        self.cancel_pending();
        let paths = self
            .selected_groups()
            .iter()
            .flat_map(|(_, g)| self.present_member_paths(g))
            .collect();
        self.start_delete(paths);
    }

    pub(super) fn run_bulk(&mut self, kind: ui::BulkKind) {
        match kind {
            ui::BulkKind::ApplySettings => self.apply_settings_to_selection(),
            ui::BulkKind::AutoTone => self.auto_tone_selection(),
            ui::BulkKind::AutoToneAll => self.auto_tone_all(),
            ui::BulkKind::Delete => self.delete_selection(),
            ui::BulkKind::SendToPhotos => self.send_to_photos(),
        }
    }

    /// The items Copy remembers, read from the preference the first time.
    /// Never holds a [`CopyItems::PER_COPY`] item.
    pub(super) fn remembered_copy_items(&mut self) -> CopyItems {
        *self.copy_items.get_or_insert_with(|| {
            let saved = (!cfg!(test))
                .then(|| crate::persist::prefs::load(COPY_ITEMS_PREF))
                .flatten();
            saved
                .map(|text| CopyItems::from_pref(&text))
                .filter(|s| *s != CopyItems::NONE)
                .unwrap_or(CopyItems::LOOK)
        })
    }

    /// Opens Copy Settings for the selected photo, with the items chosen
    /// last time ticked and the per-copy ones not. Does nothing unless
    /// exactly one photo is selected.
    pub(super) fn copy_settings(&mut self) {
        let [path] = &self.action_paths()[..] else {
            return;
        };
        let path = path.clone();
        let items = self.remembered_copy_items();
        self.copy_dialog = Some((path, items));
        self.request_redraw();
    }

    /// Copy Adjustment: copies the selected photo's remembered items with no
    /// dialog. Does nothing unless exactly one photo is selected.
    pub(super) fn quick_copy_settings(&mut self) {
        let [path] = &self.action_paths()[..] else {
            return;
        };
        let path = path.clone();
        let items = self.remembered_copy_items();
        self.copy_from(path, items);
    }

    /// The items ticked in the open Copy Settings.
    pub(super) fn set_copy_items(&mut self, items: CopyItems) {
        if let Some((_, chosen)) = &mut self.copy_dialog {
            *chosen = items;
            self.request_redraw();
        }
    }

    pub(super) fn cancel_copy_settings(&mut self) {
        self.copy_dialog = None;
        self.request_redraw();
    }

    /// Copies the open dialog's photo and items to the in-app clipboard, and
    /// remembers the items for next time, less the per-copy ones.
    pub(super) fn commit_copy_settings(&mut self) {
        let Some((path, items)) = self.copy_dialog.take() else {
            return;
        };
        if items == CopyItems::NONE {
            self.copy_dialog = Some((path, items));
            return;
        }
        let remembered = items.without_per_copy();
        self.copy_items = Some(remembered);
        // A test must never write the developer's own settings.
        if !cfg!(test) {
            if let Err(e) = crate::persist::prefs::save(COPY_ITEMS_PREF, &remembered.to_pref()) {
                eprintln!("copy settings: could not remember the items: {e}");
            }
        }
        self.copy_from(path, items);
    }

    /// Puts `items` of `path`'s edit on the in-app clipboard.
    pub(super) fn copy_from(&mut self, path: PathBuf, items: CopyItems) {
        let adj = self.edits.get(&path).copied().unwrap_or_default();
        let masks = self.masks.get(&path).cloned().unwrap_or_default();
        let touchups = self.touchups.get(&path).cloned().unwrap_or_default();
        let name = file_label(&path);
        self.copied_settings = Some(CopiedSettings {
            path,
            adj,
            masks,
            touchups,
            items,
        });
        self.set_status(
            StatusKind::Success,
            (crate::i18n::t().copied_settings_from)(&name),
        );
        self.request_redraw();
    }

    /// Applies the copied items to every selected photo.
    pub(super) fn apply_settings_to_selection(&mut self) {
        self.paste_settings_onto(self.action_paths());
    }

    /// Applies the copied items to every path.
    pub(super) fn paste_settings_onto(&mut self, mut paths: Vec<PathBuf>) {
        let Some(copied) = self.copied_settings.clone() else {
            return;
        };
        let n = self.apply_look_to(&copied.adj, copied.items, &paths);
        if copied.items.has(CopyItem::TouchUp) {
            for path in &paths {
                self.put_touchups(path, copied.touchups.clone());
            }
        }
        if copied.items.has(CopyItem::Masks) {
            // A pasted detected mask reads each photo's own detection, which
            // store_masks queues. The shown photo goes first, so its
            // detection lands ahead of the batch's.
            if let Some(i) = self
                .shown
                .path()
                .and_then(|shown| paths.iter().position(|p| p == shown))
            {
                paths.swap(0, i);
            }
            for path in &paths {
                self.put_masks(path, copied.masks.clone());
            }
        }
        if n == 0 {
            return;
        }
        self.set_status(StatusKind::Success, (crate::i18n::t().applied_settings)(n));
    }

    /// Lays `items` of `look` over every path through [`copy::merge`],
    /// and returns how many were touched. Shared by Paste and by applying a
    /// preset. Pasting Remove Chromatic Aberration turns the correction on or
    /// off as the checkbox does, measuring each photo that lacks its own scales.
    pub(super) fn apply_look_to(
        &mut self,
        look: &Adjustments,
        items: CopyItems,
        paths: &[PathBuf],
    ) -> usize {
        let n = self.edit_each(paths, |existing| copy::merge(existing, look, items));
        if items.has(CopyItem::RemoveCa) {
            self.set_ca_for(paths, look.chromatic_aberration.is_some());
        }
        n
    }

    /// Turns every selected photo black and white (V), or back to color when
    /// all of them already are. Saturation is all B&W changes.
    pub(super) fn toggle_black_and_white(&mut self) {
        let saturation = if self.selection_is_monochrome() {
            0.0
        } else {
            -100.0
        };
        self.edit_each(&self.action_paths(), |existing| Adjustments {
            saturation,
            ..existing
        });
    }

    /// Whether every photo the toolbar acts on is black and white, which is
    /// when the B&W button shows as on.
    pub(crate) fn selection_is_monochrome(&self) -> bool {
        let mut any = false;
        self.action_path_refs().all(|p| {
            any = true;
            self.edits.get(p).is_some_and(Adjustments::is_monochrome)
        }) && any
    }

    /// Replaces each path's adjustments with `edit` of them, and returns how
    /// many were touched. Grid and filmstrip
    /// thumbnails re-bake by themselves, because `edit_sig_for` hashes the
    /// live edits into the thumbnail cache key.
    pub(super) fn edit_each(
        &mut self,
        paths: &[PathBuf],
        edit: impl Fn(Adjustments) -> Adjustments,
    ) -> usize {
        if paths.is_empty() {
            return 0;
        }
        #[cfg(target_arch = "wasm32")]
        let mut changed = false;
        for path in paths {
            let existing = self.edits.get(path).copied().unwrap_or_default();
            let merged = edit(existing);
            #[cfg(target_arch = "wasm32")]
            {
                changed |= merged != existing;
            }
            self.put_edit(path, merged);
            self.folder_store.set_adjustments(path, &merged);
        }
        #[cfg(target_arch = "wasm32")]
        if changed {
            crate::web::analytics::property("develop_edit_applied", "edit_kind", "adjustment");
        }
        if let Some(shown) = self.shown.path().map(Path::to_path_buf) {
            if paths.contains(&shown) {
                self.push_adjustments();
                self.hist.invalidate();
            }
        }
        self.request_redraw();
        paths.len()
    }

    /// Save one part of `path`'s record from a job that may have outlived
    /// its folder: Auto Tone, Remove Chromatic Aberration or scoring.
    ///
    /// The folder store keys its cache by file name, so a photo it does not
    /// hold, such as one in a folder the user has left, goes straight to its
    /// own sidecar and never to a same-named record here. On the web that
    /// write runs through the handle of the photo's own folder.
    ///
    /// Adjustments go on as only the sliders the job changed, onto what the
    /// photo has saved: a slider mid-drag on the same photo is never written
    /// half-finished, and the result is saved whether the drag is then
    /// saved, undone or dropped.
    pub(super) fn save_patch(&mut self, path: &Path, patch: Patch) {
        if self.folder_store.takes_result(path) {
            // Onto what is saved, not the app's live copy, which can hold a
            // slider mid-drag. Into the cache as soon as it holds the photo,
            // whatever the lock's state: the write parks until the app holds
            // the folder.
            self.folder_store.apply_result(path, patch);
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.folder_store.patch_uncached(path, patch);
        #[cfg(target_arch = "wasm32")]
        match path.parent().and_then(|dir| self.web.dir_handle(dir)) {
            Some(handle) => self.folder_store.patch_uncached(path, patch, &handle),
            None => self
                .folder_store
                .note_persist_error(format!("no folder handle for {}", path.display())),
        }
    }

    /// A job result that joined no undo step (a run carried over from an
    /// earlier visit): set it in every edit the history would put back for
    /// `path`, so no undo, of a drag it landed in or anything older, takes
    /// it away.
    pub(super) fn keep_through_undo(
        &mut self,
        path: &Path,
        before: Adjustments,
        after: Adjustments,
    ) {
        self.history.apply_outside(path, |adj| {
            // A change that can't be merged leaves that copy as it was.
            crate::persist::folder_store::changed_onto(&before, &after, &adj).unwrap_or(adj)
        });
    }

    /// File name the copied settings came from, if any.
    pub(crate) fn copied_settings_name(&self) -> Option<String> {
        self.copied_settings.as_ref().map(|c| file_label(&c.path))
    }

    pub(crate) fn has_copied_settings(&self) -> bool {
        self.copied_settings.is_some()
    }

    /// Applies `stars` (0 clears) to every selected photo.
    pub(super) fn apply_rating_to_selection(&mut self, stars: u8) {
        let paths = self.action_paths();
        if paths.is_empty() {
            return;
        }
        #[cfg(target_arch = "wasm32")]
        if paths.iter().any(|p| self.rating_of(p) != stars) {
            crate::web::analytics::event("photo_rated");
        }
        for path in &paths {
            self.put_rating(path, stars);
        }
        if self.filter.is_some() {
            self.refilter_after_folder_store_change();
            self.resync_loupe_selection();
        }
        self.history.seal();
        let n = paths.len();
        self.set_status(
            StatusKind::Success,
            if stars == 0 {
                (crate::i18n::t().cleared_rating)(n)
            } else {
                (crate::i18n::t().rated)(n, stars)
            },
        );
        self.request_redraw();
    }

    /// Applies `flag` (`None` clears) to every selected photo.
    pub(super) fn apply_flag_to_selection(&mut self, flag: Option<Flag>) {
        let paths = self.action_paths();
        if paths.is_empty() {
            return;
        }
        for path in &paths {
            self.put_flag(path, flag);
        }
        self.after_flag_change();
        self.history.seal();
        let n = paths.len();
        self.set_status(
            StatusKind::Success,
            (crate::i18n::t().flagged)(n, flag_name(flag)),
        );
    }

    /// Sets the grid's flag filter. Does nothing in the Loupe, as
    /// `set_filter` does not.
    pub(super) fn set_flag_filter(&mut self, filter: FlagSet) {
        if self.mode == ViewMode::Loupe {
            return;
        }
        self.flag_filter = filter;
        self.recompute_visible();
        self.request_redraw();
    }

    /// Sets the grid's color label filter. Does nothing in the Loupe, as
    /// `set_filter` does not.
    pub(super) fn set_label_filter(&mut self, labels: Vec<crate::sidecar::ColorLabel>) {
        if self.mode == ViewMode::Loupe {
            return;
        }
        self.label_filter = labels;
        self.recompute_visible();
        self.request_redraw();
    }

    /// Sets or clears the star filter. Does nothing in the Loupe, because a
    /// filter change there could hide the open photo from the selection
    /// cursor. This is the only mode check for both the toolbar and the
    /// `Shift+0`..`Shift+5` shortcuts.
    pub(super) fn set_filter(&mut self, filter: Option<(Cmp, u8)>) {
        if self.mode == ViewMode::Loupe {
            return;
        }
        #[cfg(target_arch = "wasm32")]
        if self.filter != filter {
            crate::web::analytics::property(
                "filter_used",
                "filter_kind",
                if filter.is_some() { "rating" } else { "clear" },
            );
        }
        self.filter = filter;
        self.recompute_visible();
        self.request_redraw();
    }

    /// Sets the filter comparator (≥, =, ≤) and reapplies any active star
    /// filter. Does nothing in the Loupe, like `set_filter`.
    pub(super) fn set_filter_cmp(&mut self, cmp: Cmp) {
        if self.mode == ViewMode::Loupe {
            return;
        }
        self.filter_cmp = cmp;
        if let Some((_, n)) = self.filter {
            if (1..=5).contains(&n) {
                self.set_filter(Some((cmp, n)));
            }
        }
        self.request_redraw();
    }

    /// 0 when unrated.
    pub(super) fn rating_of(&self, path: &Path) -> u8 {
        self.ratings.get(path).copied().unwrap_or(0)
    }
}

/// A flag state's name as the UI shows it, `None` being Unflagged.
pub(crate) fn flag_name(flag: Option<Flag>) -> &'static str {
    let t = crate::i18n::t();
    match flag {
        Some(Flag::Pick) => t.flag_picked,
        Some(Flag::Reject) => t.flag_rejected,
        None => t.flag_unflagged,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::{load_folder, temp_folder};
    use crate::navigation::Playlist;

    /// A measurement that lands on the photo whose slider is mid-drag joins
    /// the live edit and is saved onto the saved edit, never with the
    /// half-finished drag value; the drag's own save at release writes both.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_measurement_landing_mid_drag_never_saves_the_half_finished_drag() {
        let (mut app, dir, paths) = crate::app::test_support::folder_app("ca-drag", 1);
        let photo = paths[0].clone();
        crate::decode::image_encode::encode_jpeg(
            &photo,
            64,
            48,
            &vec![128u8; 64 * 48 * 4],
            crate::decode::image_encode::JpegQuality::Export,
        )
        .unwrap();
        app.select_single(0);
        app.set_remove_ca(true);
        // A drag in progress: the live value is only in `edits`.
        let dragging = Adjustments {
            exposure: 0.7,
            ..Default::default()
        };
        app.put_edit(&photo, dragging);
        app.unsaved_edit = Some(photo.clone());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while app.remove_ca_pending() {
            assert!(std::time::Instant::now() < deadline, "measuring timed out");
            app.poll_remove_ca();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        app.folder_store
            .flush_blocking(std::time::Duration::from_secs(10));
        let mid_drag = crate::sidecar::read_record(&photo).unwrap().adjustments;
        let live = app.edits.get(&photo).copied().unwrap_or_default();
        app.save_edit();
        app.folder_store
            .flush_blocking(std::time::Duration::from_secs(10));
        let released = crate::sidecar::read_record(&photo).unwrap().adjustments;
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(mid_drag.exposure, 0.0, "nothing half-dragged was written");
        assert_eq!(live.exposure, 0.7, "the live slider stays");
        assert!(
            live.chromatic_aberration.is_some(),
            "and gains the correction"
        );
        assert_eq!(released.exposure, 0.7);
        assert!(released.chromatic_aberration.is_some());
    }

    /// A result from a run carried over from an earlier visit lands while
    /// the user drags a slider on its photo, and the drag is then undone.
    /// The result joined no undo step, so it must survive the undo, on
    /// screen and on disk.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_carried_over_result_survives_an_undo_of_the_drag_it_landed_in() {
        use crate::app::test_support::{load_folder, temp_folder};
        let (mut app, dir, paths) = crate::app::test_support::folder_app("ca-drag-undo", 1);
        let photo = paths[0].clone();
        crate::decode::image_encode::encode_jpeg(
            &photo,
            64,
            48,
            &vec![128u8; 64 * 48 * 4],
            crate::decode::image_encode::JpegQuality::Export,
        )
        .unwrap();
        app.select_single(0);
        app.set_remove_ca(true);
        let other = temp_folder("ca-drag-undo-b");
        load_folder(&mut app, &other);
        load_folder(&mut app, &dir);
        // Back in its folder, the run carries on without an undo step, and
        // the user drags a slider on the photo it is measuring.
        app.put_edit(
            &photo,
            Adjustments {
                exposure: 0.7,
                ..Default::default()
            },
        );
        app.unsaved_edit = Some(photo.clone());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while app.remove_ca_pending() {
            assert!(std::time::Instant::now() < deadline, "measuring timed out");
            app.poll_remove_ca();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        app.undo_edit();
        app.save_edit();
        app.folder_store
            .flush_blocking(std::time::Duration::from_secs(10));
        let shown = app.edits.get(&photo).copied().unwrap_or_default();
        let saved = crate::sidecar::read_record(&photo).unwrap().adjustments;
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&other);
        assert_eq!(shown.exposure, 0.0, "the drag is undone");
        assert!(shown.chromatic_aberration.is_some(), "the result stays");
        assert_eq!(saved.exposure, 0.0);
        assert!(saved.chromatic_aberration.is_some(), "and is saved");
    }

    #[test]
    fn choosing_a_representative_moves_the_cell_the_loupe_and_the_sidecar() {
        use crate::app::nav::tests::{cells, group_photos};
        let (mut app, dir, paths) = crate::app::test_support::folder_app("set-rep", 6);
        // Photo 2 sits between the members, so the group's cell moves.
        group_photos(&mut app, &[1, 3], 1);
        app.select_single(1);
        app.enter_loupe();

        app.set_group_rep(&paths[3]);

        assert_eq!(
            cells(&app),
            vec![0, 2, 3, 4, 5],
            "the cell shows the new rep"
        );
        assert_eq!(app.sel, Some(2), "the cursor follows the group's cell");
        assert_eq!(app.want.as_ref(), Some(&paths[3]), "the Loupe shows it");
        app.folder_store
            .flush_blocking(std::time::Duration::from_secs(10));
        let reloaded = crate::persist::folder_store::FolderStore::with_dir(dir.clone());
        let reps: Vec<_> = reloaded
            .groups()
            .unwrap()
            .iter()
            .map(|(_, g)| g.rep().cloned())
            .collect();
        assert_eq!(reps, vec![paths[3].file_name().map(|n| n.to_os_string())]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Values cached in memory from an earlier visit must not outlive a
    /// sidecar that no longer has them, e.g. after another tool cleared it.
    #[test]
    fn reloading_a_folder_drops_values_its_sidecars_no_longer_have() {
        let dir = temp_folder("app-folder-store-test");
        let photo = dir.join("a.jpg");
        std::fs::write(&photo, b"").unwrap();

        let mut app = App::new(None);
        app.ratings.insert(photo.clone(), 4);
        app.rotations.insert(photo.clone(), 1);
        app.edits.insert(
            photo.clone(),
            Adjustments {
                exposure: 1.0,
                ..Default::default()
            },
        );
        load_folder(&mut app, &dir);

        assert_eq!(app.ratings.get(&photo), None);
        assert_eq!(app.rotations.get(&photo), None);
        assert_eq!(app.edits.get(&photo), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Drive the signal cache load to completion the way the frame loop does.
    #[cfg(not(target_arch = "wasm32"))]
    fn finish_signal_load(app: &mut App) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while app.poll_signal_load() {
            assert!(
                std::time::Instant::now() < deadline,
                "signal load timed out"
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    /// The load runs off the UI thread, so a folder's cached signals arrive a
    /// few frames after it opens. They must still be seeded, what workers
    /// record in the meantime must not be lost, and no Vision work may start
    /// before the cache has had its say.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_folder_opened_while_its_signals_load_keeps_both_old_and_new() {
        use crate::persist::signalcache::{Signal, SignalCache};
        use crate::scoring::facequality::FaceQuality;

        let dir = temp_folder("app-folder-store-test");
        let other = temp_folder("app-folder-store-test");
        let a = dir.join("a.jpg");
        let b = dir.join("b.jpg");
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(&b, b"b").unwrap();
        let blink = FaceQuality {
            faces: 1,
            min_eye_openness: Some(0.1),
            frame: Some(crate::scoring::facequality::FaceFrame {
                center: (0.5, 0.4),
                side: 0.3,
            }),
            bounds: Some(crate::scoring::facequality::FaceBounds {
                left: 0.4,
                top: 0.3,
                right: 0.6,
                bottom: 0.5,
            }),
        };
        {
            let mut cache = SignalCache::load(&dir);
            cache.record(&a, Signal::Faces(blink));
            cache.flush_blocking(std::time::Duration::from_secs(5));
        }

        let mut app = App::new(None);
        app.load_playlist(Playlist::from_dir(&dir), dir.clone());
        assert!(
            app.request_face_quality() && app.faces.submitted() == 0,
            "Vision work waits for the cache and submits nothing"
        );
        let two_faces = FaceQuality {
            faces: 2,
            min_eye_openness: None,
            frame: None,
            bounds: None,
        };
        app.signals.record(&b, Signal::Faces(two_faces));

        finish_signal_load(&mut app);
        // The folder's lock lands with its records; until then nothing is
        // written into it.
        crate::app::test_support::wait_for_folder_store(&mut app);
        assert_eq!(app.face_quality_of(&a), Some(blink), "seeded from disk");
        assert_eq!(
            app.signals.get(&b).and_then(|s| s.faces),
            Some(two_faces),
            "recorded during the load"
        );

        app.load_playlist(Playlist::from_dir(&other), other.clone());
        finish_signal_load(&mut app);
        assert_eq!(
            SignalCache::load(&dir).get(&b).and_then(|s| s.faces),
            Some(two_faces),
            "leaving the folder writes what was recorded during its load"
        );

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&other);
    }

    /// Rating a photo below an active "≥N" filter drops it from `visible` and
    /// leaves `sel` as `None` in the Loupe. A later rating must still apply to
    /// the photo on screen (`want`).
    #[test]
    fn rating_a_loupe_photo_applies_even_when_sel_has_gone_stale() {
        let dir = temp_folder("app-folder-store-test");
        let photo = dir.join("a.jpg");
        std::fs::write(&photo, b"").unwrap();

        let mut app = App::new(None);
        app.playlist = Some(Playlist::from_dir(&dir));
        app.mode = ViewMode::Loupe;
        app.recompute_visible();
        app.want = Some(photo.clone());
        app.sel = None;

        app.set_rating(3);
        assert_eq!(
            app.ratings.get(&photo),
            Some(&3),
            "rating the photo the user is looking at must apply even when \
             `sel` has gone stale (None) while in Loupe"
        );

        app.folder_store
            .flush_blocking(std::time::Duration::from_secs(10));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The selection's coverage of Unflagged, Picked and Rejected.
    fn coverage(app: &App) -> [FlagCoverage; 3] {
        [None, Some(Flag::Pick), Some(Flag::Reject)].map(|f| app.selection_flag_coverage(f))
    }

    #[test]
    fn flags_apply_to_one_photo_or_the_selection_and_report_mixed_coverage() {
        let (mut app, dir, paths) = crate::app::test_support::folder_app("flag-sel", 3);
        app.set_flag_filter(FlagSet::ALL);
        app.selected = (0..3).collect();
        app.sel = Some(0);
        app.apply_ui_actions(vec![ui::UiAction::SetFlag(Some(Flag::Pick))]);
        assert!(!app.confirm_open(), "a multi-photo flag does not ask");
        assert!(paths.iter().all(|p| app.flag_of(p) == Some(Flag::Pick)));
        assert_eq!(
            coverage(&app),
            [FlagCoverage::None, FlagCoverage::All, FlagCoverage::None]
        );

        app.select_single(1);
        app.apply_ui_actions(vec![ui::UiAction::SetFlag(Some(Flag::Reject))]);
        assert_eq!(
            app.flag_of(&paths[1]),
            Some(Flag::Reject),
            "Reject replaces Pick"
        );
        assert_eq!(
            app.flag_of(&paths[0]),
            Some(Flag::Pick),
            "the others keep theirs"
        );
        assert_eq!(
            coverage(&app),
            [FlagCoverage::None, FlagCoverage::None, FlagCoverage::All]
        );

        app.selected = (0..3).collect();
        assert_eq!(
            coverage(&app),
            [FlagCoverage::None, FlagCoverage::Some, FlagCoverage::Some]
        );

        app.select_single(1);
        app.apply_ui_actions(vec![ui::UiAction::SetFlag(None)]);
        assert_eq!(app.flag_of(&paths[1]), None);
        app.selected = (0..3).collect();
        assert_eq!(
            coverage(&app),
            [FlagCoverage::Some, FlagCoverage::Some, FlagCoverage::None],
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_grid_hides_rejects_by_default_and_the_flag_filter_narrows_the_star_filter() {
        let (mut app, dir, paths) = crate::app::test_support::folder_app("flag-filter", 4);
        app.folder_store.set_flag(&paths[0], Some(Flag::Pick));
        app.folder_store.set_flag(&paths[1], Some(Flag::Pick));
        app.set_rating_of(paths[1].clone(), 3);
        app.recompute_visible();
        assert_eq!(app.flag_filter(), FlagSet::NOT_REJECTED);
        assert_eq!(app.visible_len(), 4);

        app.select_single(2);
        app.apply_ui_actions(vec![ui::UiAction::SetFlag(Some(Flag::Reject))]);
        assert_eq!(app.visible_len(), 3, "a reject leaves the default view");

        let shown = |app: &mut App, f| {
            app.apply_ui_actions(vec![ui::UiAction::SetFlagFilter(f)]);
            app.visible_len()
        };
        assert_eq!(shown(&mut app, FlagSet::ALL), 4);
        assert_eq!(shown(&mut app, FlagSet::default()), 4, "none lit shows all");
        assert_eq!(shown(&mut app, FlagSet::only(Some(Flag::Reject))), 1);
        assert_eq!(shown(&mut app, FlagSet::only(None)), 1);
        let both = FlagSet::only(None).toggled(Some(Flag::Reject));
        assert_eq!(shown(&mut app, both), 2, "lit flags add up");
        assert_eq!(shown(&mut app, FlagSet::only(Some(Flag::Pick))), 2);
        app.set_filter(Some((Cmp::Gte, 3)));
        assert_eq!(app.visible_len(), 1, "both filters apply");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_label_filter_shows_photos_with_any_lit_label() {
        use crate::sidecar::ColorLabel;
        let (mut app, dir, paths) = crate::app::test_support::folder_app("label-filter", 4);
        app.folder_store.set_label(&paths[0], Some(ColorLabel::Red));
        app.folder_store
            .set_label(&paths[1], Some(ColorLabel::Purple));
        app.folder_store
            .set_label(&paths[2], Some(ColorLabel::Blue));

        let shown = |app: &mut App, f: Vec<ColorLabel>| {
            app.apply_ui_actions(vec![ui::UiAction::SetLabelFilter(f)]);
            app.visible_len()
        };
        assert_eq!(shown(&mut app, vec![]), 4);
        assert_eq!(shown(&mut app, vec![ColorLabel::Purple]), 1);
        assert_eq!(shown(&mut app, vec![ColorLabel::Red, ColorLabel::Blue]), 2);
        assert_eq!(shown(&mut app, vec![ColorLabel::Green]), 0);

        shown(&mut app, vec![ColorLabel::Red]);
        app.select_single(0);
        app.toggle_label(ColorLabel::Red);
        assert_eq!(
            app.visible_len(),
            0,
            "clearing the label drops it from view"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_filter_is_a_no_op_in_loupe_mode() {
        let mut app = App::new(None);
        app.mode = ViewMode::Loupe;
        app.set_filter(Some((Cmp::Gte, 5)));
        assert_eq!(
            app.filter, None,
            "the filter must not change while a photo is open in the Loupe"
        );
    }

    #[test]
    fn set_filter_cmp_is_a_no_op_in_loupe_mode() {
        let mut app = App::new(None);
        app.mode = ViewMode::Loupe;
        let before = app.filter_cmp;
        app.set_filter_cmp(Cmp::Lte);
        assert_eq!(
            app.filter_cmp, before,
            "the filter comparator must not change while a photo is open in the Loupe"
        );
    }
}
