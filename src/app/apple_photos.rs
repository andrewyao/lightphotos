// SPDX-License-Identifier: MIT OR Apache-2.0

//! The App side of `crate::apple_photos`: opening the library, bringing a
//! month up to date when it opens, and downloading the originals the Loupe
//! asks for.

use super::*;

use crate::apple_photos as photos;
use crate::worker_pool::WorkerPool;

/// Whether this build can open Apple Photos.
pub(crate) const AVAILABLE: bool = cfg!(all(target_os = "macos", feature = "apple-photos"));

/// Enough for the photo on screen and one neighbor. More would share the
/// same connection and bring the photo on screen in later.
const DOWNLOADS: usize = 2;
/// Photos waiting to download, newest first. Stepping fast through a month
/// drops the ones stepped past.
const MAX_WAITING: usize = 8;

/// What the library scan came to.
#[cfg(all(target_os = "macos", feature = "apple-photos"))]
enum Scan {
    Ready(PathBuf),
    NoAccess(photos::Access),
    Failed(String),
}

#[cfg(all(target_os = "macos", feature = "apple-photos"))]
type Synced = (PathBuf, Result<photos::Synced, String>);

#[derive(Default)]
pub(crate) struct ApplePhotos {
    #[cfg(all(target_os = "macos", feature = "apple-photos"))]
    scan: Option<Receiver<Scan>>,
    #[cfg(all(target_os = "macos", feature = "apple-photos"))]
    syncs: Vec<Receiver<Synced>>,
    #[cfg(all(target_os = "macos", feature = "apple-photos"))]
    pub(super) form: Option<super::photos_send::SendForm>,
    #[cfg(all(target_os = "macos", feature = "apple-photos"))]
    pub(super) sending: Option<super::photos_send::Sending>,
    /// The open month changed in Photos and lists again once the Grid shows.
    reload: Option<PathBuf>,
    /// Started by the first download, so an app that never opens Apple
    /// Photos has no threads for it.
    pool: Option<WorkerPool<PathBuf, ()>>,
    waiting: VecDeque<PathBuf>,
    downloading: HashSet<PathBuf>,
    /// Not asked for again until the photo is opened again.
    failed: HashSet<PathBuf>,
}

impl App {
    /// Ask for access if it was never given, then show the library's newest
    /// month. The user may take a while to answer, so it runs off the UI
    /// thread and [`Self::poll_apple_photos`] takes the result.
    #[cfg(all(target_os = "macos", feature = "apple-photos"))]
    pub(super) fn open_apple_photos(&mut self) {
        if self.apple_photos.scan.is_some() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("apple-photos-scan".into())
            .spawn(move || {
                let scan = match photos::ask_access() {
                    photos::Access::Granted => match photos::scan_library() {
                        Ok(root) => Scan::Ready(root),
                        Err(e) => Scan::Failed(e),
                    },
                    access => Scan::NoAccess(access),
                };
                let _ = tx.send(scan);
            });
        let t = crate::i18n::t();
        match spawned {
            Ok(_) => {
                self.apple_photos.scan = Some(rx);
                self.set_status(StatusKind::Progress, t.apple_photos_opening.into());
            }
            Err(e) => {
                self.set_status(StatusKind::Error, (t.apple_photos_failed)(&e.to_string()));
            }
        }
        self.request_redraw();
    }

    #[cfg(not(all(target_os = "macos", feature = "apple-photos")))]
    pub(super) fn open_apple_photos(&mut self) {}

    /// Bring the month `dir` up to date in the background. The Grid shows
    /// what is on disk meanwhile.
    #[cfg(all(target_os = "macos", feature = "apple-photos"))]
    pub(super) fn sync_apple_photos_month(&mut self, dir: &Path) {
        self.apple_photos.reload = None;
        if !photos::is_month(dir) {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let month = dir.to_path_buf();
        let spawned = std::thread::Builder::new()
            .name("apple-photos-sync".into())
            .spawn(move || {
                let synced = photos::sync_month(&month);
                let _ = tx.send((month, synced));
            });
        match spawned {
            Ok(_) => self.apple_photos.syncs.push(rx),
            Err(e) => eprintln!("[apple-photos] sync: {e}"),
        }
    }

    #[cfg(not(all(target_os = "macos", feature = "apple-photos")))]
    pub(super) fn sync_apple_photos_month(&mut self, _dir: &Path) {
        self.apple_photos.reload = None;
    }

    /// `dir`'s listing changed under the app. Lists it again if it is open.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn apple_photos_month_changed(&mut self, dir: &Path) {
        if self.open_dir() == Some(dir) {
            self.apple_photos.reload = Some(dir.to_path_buf());
        }
    }

    /// Take what the background work finished and start the downloads the
    /// Loupe asked for. Returns whether any is still running.
    pub(crate) fn poll_apple_photos(&mut self) -> bool {
        #[cfg(all(target_os = "macos", feature = "apple-photos"))]
        let listing = self.poll_apple_photos_listing() | self.poll_send();
        #[cfg(not(all(target_os = "macos", feature = "apple-photos")))]
        let listing = false;
        #[cfg(not(target_arch = "wasm32"))]
        self.reload_apple_photos_month();
        self.land_downloads();
        self.start_downloads();
        listing || !self.apple_photos.downloading.is_empty()
    }

    #[cfg(all(target_os = "macos", feature = "apple-photos"))]
    fn poll_apple_photos_listing(&mut self) -> bool {
        use std::sync::mpsc::TryRecvError;
        let t = crate::i18n::t();
        if let Some(rx) = &self.apple_photos.scan {
            let scan = match rx.try_recv() {
                Ok(scan) => Some(scan),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(Scan::Failed("the scan stopped".into())),
            };
            if let Some(scan) = scan {
                self.apple_photos.scan = None;
                self.status = None;
                match scan {
                    Scan::Ready(root) => self.show_apple_photos(&root),
                    Scan::NoAccess(access) => {
                        self.set_status(StatusKind::Error, no_access_text(access));
                    }
                    Scan::Failed(e) => {
                        self.set_status(StatusKind::Error, (t.apple_photos_failed)(&e));
                    }
                }
                self.request_redraw();
            }
        }
        let mut landed: Vec<Synced> = Vec::new();
        self.apple_photos.syncs.retain(|rx| match rx.try_recv() {
            Ok(synced) => {
                landed.push(synced);
                false
            }
            Err(TryRecvError::Empty) => true,
            Err(TryRecvError::Disconnected) => false,
        });
        for (dir, synced) in landed {
            if self.open_dir() != Some(dir.as_path()) {
                continue;
            }
            match synced {
                Ok(photos::Synced::Changed) => self.apple_photos.reload = Some(dir),
                Ok(photos::Synced::Same) => {}
                Ok(photos::Synced::NoAccess(access)) => {
                    self.set_status(StatusKind::Error, no_access_text(access));
                }
                Err(e) => self.set_status(StatusKind::Error, (t.apple_photos_failed)(&e)),
            }
            self.request_redraw();
        }
        self.apple_photos.scan.is_some() || !self.apple_photos.syncs.is_empty()
    }

    /// Add the mirror to the Folders list and open its newest month.
    #[cfg(all(target_os = "macos", feature = "apple-photos"))]
    fn show_apple_photos(&mut self, root: &Path) {
        self.rescan_children(root);
        let newest = |dir: &Path| {
            let dated = |p: &PathBuf| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(|c: char| c.is_ascii_digit()))
            };
            crate::navigation::list_subdirs(dir)
                .into_iter()
                .rfind(dated)
        };
        let month = newest(root).and_then(|year| newest(&year));
        self.add_root(root);
        self.open(month.unwrap_or_else(|| root.to_path_buf()));
    }

    /// List the open month again after it changed. Waits for the Grid,
    /// since reloading takes the photo out of the Loupe, and for jobs that
    /// count on the listing.
    #[cfg(not(target_arch = "wasm32"))]
    fn reload_apple_photos_month(&mut self) {
        if self.mode != ViewMode::Grid || self.bulk_delete.is_some() {
            return;
        }
        let Some(dir) = self.apple_photos.reload.take() else {
            return;
        };
        if self.open_dir() != Some(dir.as_path()) {
            return;
        }
        let kept = self.selected_path();
        self.load_folder(dir);
        let cell = kept.and_then(|path| {
            let idx = self.playlist.as_ref()?.index_of(path.file_name()?)?;
            self.place_of(idx).cell()
        });
        if let Some(cell) = cell {
            self.select_single(cell);
        }
    }

    /// Queue the originals the loader found missing. Only the Loupe
    /// downloads: a click in the Grid must not cost the user a transfer.
    fn start_downloads(&mut self) {
        let Some(loader) = self.loader.as_mut() else {
            return;
        };
        let asked = loader.take_missing_originals();
        if self.mode != ViewMode::Loupe {
            self.apple_photos.waiting.clear();
            return;
        }
        let state = &mut self.apple_photos;
        for path in asked {
            if state.downloading.contains(&path) || state.failed.contains(&path) {
                continue;
            }
            state.waiting.retain(|p| *p != path);
            state.waiting.push_front(path);
        }
        // The photo on screen goes ahead of whatever was asked for since.
        if let Some(at) = state
            .waiting
            .iter()
            .position(|p| self.want.as_ref() == Some(p))
        {
            if let Some(path) = state.waiting.remove(at) {
                state.waiting.push_front(path);
            }
        }
        state.waiting.truncate(MAX_WAITING);
        while state.downloading.len() < DOWNLOADS {
            let Some(path) = state.waiting.pop_front() else {
                break;
            };
            let pool = state.pool.get_or_insert_with(|| {
                WorkerPool::spawn(
                    "apple-photos-download",
                    DOWNLOADS,
                    || {},
                    |path: &PathBuf| photos::ensure_local(path),
                    |_| "the download panicked".into(),
                )
            });
            if pool.workers() == 0 || !pool.submit(path.clone()) {
                state.failed.insert(path);
                break;
            }
            state.downloading.insert(path);
        }
        if self
            .want
            .as_ref()
            .is_some_and(|w| state.downloading.contains(w))
        {
            let text = crate::i18n::t().photo_downloading;
            let shown = self.status().is_some_and(|(_, s)| s == text);
            // Renewed each poll, so it stays for as long as the download.
            self.set_status(StatusKind::Progress, text.into());
            if !shown {
                self.request_redraw();
            }
        }
    }

    fn land_downloads(&mut self) {
        let Some(pool) = &self.apple_photos.pool else {
            return;
        };
        for (path, result) in pool.poll() {
            self.apple_photos.downloading.remove(&path);
            let showing = self.want.as_ref() == Some(&path) && self.mode == ViewMode::Loupe;
            match result {
                Ok(()) => {
                    // Read from the empty stub, if it was read at all.
                    self.exif_cache.remove(&path);
                    if showing {
                        self.status = None;
                        self.load_selected();
                    }
                }
                Err(e) => {
                    eprintln!("[apple-photos] {}: {e}", path.display());
                    self.apple_photos.failed.insert(path);
                    if showing {
                        let text = (crate::i18n::t().photo_download_failed)(&e);
                        self.set_status(StatusKind::Error, text);
                    }
                }
            }
            self.request_neighbors();
            self.request_redraw();
        }
    }

    /// The user opened `path` again, so a download that failed gets another
    /// try.
    pub(super) fn retry_download(&mut self, path: &Path) {
        self.apple_photos.failed.remove(path);
        #[cfg(all(target_os = "macos", feature = "apple-photos"))]
        photos::touch(path);
    }
}

/// `photos_send` for a build without Apple Photos, where nothing can be sent.
#[cfg(not(all(target_os = "macos", feature = "apple-photos")))]
impl App {
    pub(crate) fn send_to_photos_offered(&self) -> bool {
        false
    }

    pub(crate) fn sending_to_photos(&self) -> bool {
        false
    }

    pub(super) fn request_send_to_photos(&mut self) {}

    pub(super) fn set_send_favorites(&mut self, _on: bool) {}

    pub(crate) fn send_ready(&self) -> bool {
        false
    }

    pub(super) fn send_to_photos(&mut self) {}

    pub(super) fn on_versions_rendered(&mut self, _outcomes: Vec<crate::export::ExportOutcome>) {}
}

#[cfg(all(target_os = "macos", feature = "apple-photos"))]
fn no_access_text(access: photos::Access) -> String {
    let t = crate::i18n::t();
    match access {
        photos::Access::Restricted => t.apple_photos_restricted.into(),
        photos::Access::NoBundle => {
            (t.apple_photos_failed)("this copy wasn't started from LightPhotos.app")
        }
        photos::Access::Granted | photos::Access::Denied => t.apple_photos_denied.into(),
    }
}

#[cfg(test)]
#[cfg(all(target_os = "macos", feature = "apple-photos"))]
pub(super) mod tests {
    use super::super::test_support::{visible_names, wait_for_folder_store};
    use super::*;
    use crate::apple_photos::kit;
    use crate::jobs::loader::Loader;
    use std::time::Duration;

    pub(crate) const TWO: &[(&str, &str, u64)] = &[
        ("AAAAAAAA-1/L0/001", "IMG_1.JPG", 20_000),
        ("BBBBBBBB-2/L0/001", "IMG_2.JPG", 20_001),
    ];

    /// Runs frames until `done`.
    pub(crate) fn until(app: &mut App, what: &str, done: impl Fn(&App) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done(app) {
            assert!(Instant::now() < deadline, "timed out: {what}");
            app.poll_apple_photos();
            app.poll_folder_store_load();
            app.pump_folder_store();
            if let Some(loader) = &mut app.loader {
                loader.poll_all();
            }
            app.try_show();
            app.poll_delete();
            let outcomes = app.poll_exporter();
            if !outcomes.is_empty() {
                app.on_export_outcomes(outcomes);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// An App with the library's only month listed in the Grid.
    pub(crate) fn browsing(photos: usize) -> App {
        let mut app = App::new(None);
        app.loader = Some(Loader::new(
            16384,
            crate::jobs::cache_limits::CacheLimits::PLATFORM,
        ));
        app.open_apple_photos();
        until(&mut app, "the month lists", |a| a.visible.len() == photos);
        wait_for_folder_store(&mut app);
        app
    }

    fn downloads() -> Vec<String> {
        kit::library().downloads.clone()
    }

    #[test]
    fn opening_the_library_lists_its_newest_month_and_downloads_nothing() {
        let _turn = kit::only(TWO);
        let mut app = browsing(2);
        assert_eq!(visible_names(&app).len(), 2);
        app.select_single(0);
        for _ in 0..5 {
            app.request_neighbors();
            app.poll_apple_photos();
        }
        assert!(downloads().is_empty(), "the Grid never downloads");
        let path = app.selected_path().unwrap();
        assert_eq!(
            crate::apple_photos::display_name(&path).as_deref(),
            Some("IMG_1.JPG")
        );
    }

    #[test]
    fn the_loupe_downloads_the_photo_then_decodes_it() {
        let _turn = kit::only(TWO);
        let mut app = browsing(2);
        app.select_single(0);
        let path = app.selected_path().unwrap();
        app.enter_loupe();
        let target = app.preview_px();
        until(&mut app, "the preview decodes", |a| {
            let loader = a.loader.as_ref().unwrap();
            loader.get_preview(&path, target).is_some()
        });
        assert_eq!(downloads()[0], TWO[0].0, "the photo on screen goes first");
        assert!(!crate::apple_photos::is_stub(&path));
    }

    #[test]
    fn a_failed_download_is_said_once_and_tried_again_on_reopening() {
        let _turn = kit::only(&TWO[..1]);
        kit::library().original = Err("offline".into());
        let mut app = browsing(1);
        app.select_single(0);
        let path = app.selected_path().unwrap();
        app.enter_loupe();
        until(&mut app, "the failure shows", |a| {
            a.status_text().is_some_and(|s| s.contains("offline"))
        });
        for _ in 0..20 {
            app.try_show();
            app.poll_apple_photos();
        }
        assert_eq!(downloads().len(), 1);

        kit::library().original = Ok(vec![1]);
        app.enter_grid();
        app.enter_loupe();
        until(&mut app, "the retry lands", |_| {
            !crate::apple_photos::is_stub(&path)
        });
    }

    #[test]
    fn a_photo_new_in_photos_joins_the_open_month_and_the_selection_stays() {
        let _turn = kit::only(TWO);
        let mut app = browsing(2);
        app.select_single(1);
        let kept = app.selected_path();
        let dir = app.open_dir().unwrap().to_path_buf();
        kit::library().photos.push(kit::FakePhoto {
            id: "CCCCCCCC-3/L0/001".into(),
            name: "IMG_0.JPG".into(),
            taken: std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(19_999 * 86_400),
        });
        app.sync_apple_photos_month(&dir);
        until(&mut app, "the new photo lists", |a| a.visible.len() == 3);
        assert_eq!(app.selected_path(), kept);
    }

    #[test]
    fn without_access_the_month_stays_and_the_user_is_told() {
        let _turn = kit::only(TWO);
        let mut app = browsing(2);
        let dir = app.open_dir().unwrap().to_path_buf();
        for access in [
            photos::Access::Denied,
            photos::Access::Restricted,
            photos::Access::NoBundle,
        ] {
            {
                let mut library = kit::library();
                library.access = access;
                library.photos.clear();
            }
            app.sync_apple_photos_month(&dir);
            let text = no_access_text(access);
            until(&mut app, "the reason shows", |a| {
                a.status_text() == Some(text.as_str())
            });
            assert_eq!(app.visible.len(), 2);
        }
    }

    #[test]
    fn saying_no_to_macos_keeps_the_photos_without_an_error() {
        let _turn = kit::only(TWO);
        let mut app = browsing(2);
        kit::library().allow_delete = false;
        let pl = app.playlist.as_ref().unwrap();
        let paths: Vec<PathBuf> = pl.entries().to_vec();
        app.start_delete(paths.clone());
        until(&mut app, "the delete ends", |a| !a.bulk_delete_running());
        assert_eq!(app.visible.len(), 2);
        assert!(!matches!(app.status(), Some((StatusKind::Error, _))));
        assert!(paths.iter().all(|p| p.exists()));

        kit::library().allow_delete = true;
        app.start_delete(paths.clone());
        until(&mut app, "the delete ends", |a| !a.bulk_delete_running());
        assert!(app.visible.is_empty());
        assert!(kit::library().photos.is_empty());
    }

    #[test]
    fn delete_leaves_the_asking_to_macos_and_never_says_trash() {
        use winit::keyboard::KeyCode;
        let _turn = kit::only(TWO);
        let mut app = browsing(2);
        app.select_single(0);
        kit::library().allow_delete = false;
        app.handle_key(KeyCode::Delete);
        assert!(!app.confirm_open(), "no dialog of our own");
        let t = crate::i18n::t();
        assert_eq!(app.status_text(), Some((t.photos_deleting)(0, 1).as_str()));
        until(&mut app, "the delete ends", |a| !a.bulk_delete_running());
        assert_eq!(app.visible.len(), 2, "macOS asked, and was told no");

        kit::library().allow_delete = true;
        app.select_single(0);
        app.handle_key(KeyCode::Delete);
        until(&mut app, "the delete ends", |a| !a.bulk_delete_running());
        assert_eq!(app.visible.len(), 1);
        assert_eq!(app.status_text(), Some((t.photos_deleted)(1).as_str()));
    }

    #[test]
    fn delete_stack_still_asks_but_not_about_the_trash() {
        let _turn = kit::only(TWO);
        let mut app = browsing(2);
        app.selected = [0, 1].into();
        app.sel = Some(0);
        app.group_selected();
        app.request_delete_group();
        let t = crate::i18n::t();
        let painted = crate::app::test_support::settled(&mut app);
        assert!(
            painted.has(&(t.photos_delete_n)(2)),
            "{:?}",
            painted.texts()
        );
        assert!(!painted.any_containing("Trash"), "{:?}", painted.texts());
    }

    #[test]
    fn exporting_needs_a_folder_outside_the_mirror() {
        let _turn = kit::only(TWO);
        let mut app = browsing(2);
        app.select_single(0);
        let blocked = Some(crate::i18n::t().export_needs_folder);
        assert_eq!(app.export_blocker(), blocked);
    }

    #[test]
    fn a_thumbnail_outlives_the_download() {
        let _turn = kit::only(&TWO[..1]);
        let app = browsing(1);
        let path = app
            .playlist
            .as_ref()
            .unwrap()
            .entry(0)
            .unwrap()
            .to_path_buf();
        let cache = crate::jobs::thumbnail::ThumbCache::new();
        assert_eq!(cache.get_or_make(&path).unwrap().width, 2);
        photos::ensure_local(&path).unwrap();
        crate::jobs::thumbnail::sweep_orphans(path.parent().unwrap());
        let after = cache.get_or_make(&path).unwrap();
        assert_eq!(after.width, 2, "read from the cache, not decoded again");

        photos::evict_all();
        assert!(photos::is_stub(&path));
        crate::jobs::thumbnail::sweep_orphans(path.parent().unwrap());
        let entries = || {
            let dir = path.parent().unwrap().join(crate::sidecar::SIDECAR_DIR);
            crate::navigation::list_subdirs(&dir).len() + std::fs::read_dir(dir).unwrap().count()
        };
        let kept = entries();
        cache.get_or_make(&path).unwrap();
        assert_eq!(entries(), kept, "the entry was still there");
    }

    #[test]
    fn metadata_read_from_the_stub_is_dropped_when_the_original_lands() {
        let _turn = kit::only(&TWO[..1]);
        let mut app = browsing(1);
        app.select_single(0);
        let path = app.selected_path().unwrap();
        app.exif_cache.insert(path.clone(), Default::default());
        app.enter_loupe();
        until(&mut app, "the original lands", |a| {
            !photos::is_stub(&path) && a.apple_photos.downloading.is_empty()
        });
        assert!(!app.exif_cache.contains_key(&path));
    }

    #[test]
    fn a_deleted_photo_that_comes_back_has_its_rating() {
        let _turn = kit::only(TWO);
        let mut app = browsing(2);
        let path = app.playlist.as_ref().unwrap().entries()[0].clone();
        app.set_rating_of(path.clone(), 4);
        app.start_delete(vec![path.clone()]);
        until(&mut app, "the delete ends", |a| !a.bulk_delete_running());
        assert_eq!(app.visible.len(), 1);

        kit::library().photos.push(kit::FakePhoto {
            id: TWO[0].0.into(),
            name: TWO[0].1.into(),
            taken: std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(20_000 * 86_400),
        });
        let dir = path.parent().unwrap().to_path_buf();
        app.sync_apple_photos_month(&dir);
        until(&mut app, "it lists again", |a| a.visible.len() == 2);
        wait_for_folder_store(&mut app);
        assert_eq!(app.rating_of(&path), 4);
    }

    /// Sending and deleting reach the person's library on every device, so
    /// they stay with the person.
    #[test]
    fn no_command_sends_or_deletes() {
        for command in crate::command::Command::examples() {
            let id = command.id();
            for word in ["send", "delete", "trash", "photos"] {
                assert!(!id.contains(word), "{id}");
            }
        }
    }
}
