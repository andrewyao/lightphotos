// SPDX-License-Identifier: MIT OR Apache-2.0

//! Finds what the search index lacks: one low-priority thread walks folders
//! and sends back, a folder at a time, the photos still to index. It checks
//! the index as it goes, since that reads every photo's file record, which
//! is too slow for the UI thread. It never reads a photo's contents.

use std::collections::HashSet;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::sync::Arc;

use crate::jobs::index::{photo_key, Configs};
use crate::navigation::{list_subdirs, Playlist};
use crate::search::store::{ConfigId, SearchStore};

/// How far below a root the walk goes.
const MAX_DEPTH: usize = 32;

/// What to look through.
pub enum Scope {
    /// These folders and all below them.
    Roots(Vec<PathBuf>),
    /// This one folder.
    Folder(PathBuf),
}

/// One folder as the walk found it.
#[derive(Debug, PartialEq)]
pub struct Found {
    pub dir: PathBuf,
    pub photos: usize,
    /// The photos to index.
    pub todo: Vec<PathBuf>,
    /// How many more have no contents on this computer, so indexing them
    /// would download them.
    pub away: usize,
    /// Whether the walk changed what the folder lists, for Apple Photos.
    pub changed: bool,
}

pub enum Event {
    Folder(Found),
    /// The walk is over. `Err` when the index could not be read.
    Done(Result<(), String>),
}

/// A walk under way. Dropping it stops the thread.
pub struct Walk {
    events: Receiver<Event>,
    cancel: Arc<AtomicBool>,
}

impl Drop for Walk {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Walk {
    /// `model` is whether the search model is downloaded, and so whether a
    /// photo without a vector counts as one to index.
    pub fn start(catalog_dir: PathBuf, scope: Scope, model: bool) -> std::io::Result<Walk> {
        let (tx, events) = std::sync::mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&cancel);
        std::thread::Builder::new()
            .name("library-walk".into())
            .spawn(move || {
                crate::jobs::score::lower_priority();
                let result = walk(&catalog_dir, scope, model, &tx, &stop);
                let _ = tx.send(Event::Done(result));
            })?;
        Ok(Walk { events, cancel })
    }

    /// The next event, without waiting for one.
    pub fn poll(&self) -> Option<Event> {
        match self.events.try_recv() {
            Ok(event) => Some(event),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Event::Done(Err("the walk stopped".into()))),
        }
    }
}

struct Walker<'a> {
    store: SearchStore,
    configs: Vec<ConfigId>,
    /// Whether Apple Photos can send a photo that isn't here.
    can_fetch: bool,
    events: &'a Sender<Event>,
    cancel: &'a AtomicBool,
    /// Folders by canonical path, so a link back up ends there.
    seen: HashSet<PathBuf>,
}

fn walk(
    catalog_dir: &Path,
    scope: Scope,
    model: bool,
    events: &Sender<Event>,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let store = SearchStore::open(catalog_dir).map_err(|e| e.to_string())?;
    let configs = Configs::open(&store, model)
        .map_err(|e| e.to_string())?
        .all();
    let mut walker = Walker {
        store,
        configs,
        can_fetch: crate::apple_photos::can_fetch(),
        events,
        cancel,
        seen: HashSet::new(),
    };
    match scope {
        Scope::Folder(dir) => walker.folder(dir, false),
        Scope::Roots(roots) => {
            for root in roots {
                // A drive that isn't plugged in keeps its rows.
                if !crate::shell::access::reachable(&root) {
                    continue;
                }
                walker.root(root)?;
            }
            Ok(())
        }
    }
}

/// Visit `root` and every folder below it, until `visit` breaks. `seen` holds
/// the folders already visited, by canonical path, so a link back up ends.
fn each_folder(
    root: PathBuf,
    seen: &mut HashSet<PathBuf>,
    mut visit: impl FnMut(PathBuf) -> ControlFlow<()>,
) {
    let mut stack = vec![(root, 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(canonical) = std::fs::canonicalize(&dir) else {
            continue;
        };
        if !seen.insert(canonical) {
            continue;
        }
        if depth < MAX_DEPTH {
            // Taken from the end, so of folders named by date the newest
            // comes first.
            stack.extend(list_subdirs(&dir).into_iter().map(|d| (d, depth + 1)));
        }
        if visit(dir).is_break() {
            return;
        }
    }
}

/// The photos in and below some folders, by name alone: no file is opened.
#[derive(Default)]
pub struct Listing {
    pub photos: Vec<PathBuf>,
    /// The folders asked for that aren't there, as on an unplugged drive.
    pub missing: Vec<PathBuf>,
    /// Months of Apple Photos whose photos have no files yet. Making them
    /// asks Photos about each photo, which is too slow for a search.
    pub unopened_months: usize,
}

/// List every photo in `roots` and below, each folder once, in path order.
pub fn list_photos(roots: &[PathBuf]) -> Listing {
    let mut listing = Listing::default();
    let mut seen = HashSet::new();
    for root in roots {
        if !crate::shell::access::reachable(root) {
            listing.missing.push(root.clone());
            continue;
        }
        each_folder(root.clone(), &mut seen, |dir| {
            #[cfg(all(target_os = "macos", feature = "apple-photos"))]
            if crate::apple_photos::is_unopened_month(&dir) {
                listing.unopened_months += 1;
            }
            listing
                .photos
                .extend_from_slice(Playlist::from_dir(&dir).entries());
            ControlFlow::Continue(())
        });
    }
    listing.photos.sort();
    listing
}

impl Walker<'_> {
    fn stopped(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    fn root(&mut self, root: PathBuf) -> Result<(), String> {
        #[cfg(all(target_os = "macos", feature = "apple-photos"))]
        if crate::apple_photos::root() == Some(root.as_path()) {
            return self.apple_photos();
        }
        let mut seen = std::mem::take(&mut self.seen);
        let mut result = Ok(());
        each_folder(root, &mut seen, |dir| {
            if self.stopped() {
                return ControlFlow::Break(());
            }
            result = self.folder(dir, false);
            match result {
                Ok(()) => ControlFlow::Continue(()),
                Err(_) => ControlFlow::Break(()),
            }
        });
        self.seen = seen;
        result
    }

    /// Every month of the library. A month nobody opened has no files yet,
    /// so each is brought up to date before it is looked through.
    #[cfg(all(target_os = "macos", feature = "apple-photos"))]
    fn apple_photos(&mut self) -> Result<(), String> {
        let library = match crate::apple_photos::list_library() {
            Ok(Some(library)) => library,
            Ok(None) => return Ok(()),
            Err(e) => {
                eprintln!("[search] Apple Photos: {e}");
                return Ok(());
            }
        };
        for month in library.months() {
            if self.stopped() {
                return Ok(());
            }
            match library.sync(&month) {
                Ok(synced) => {
                    let changed = synced == crate::apple_photos::Synced::Changed;
                    self.folder(month, changed)?;
                }
                Err(e) => eprintln!("[search] {}: {e}", month.display()),
            }
        }
        Ok(())
    }

    fn folder(&mut self, dir: PathBuf, changed: bool) -> Result<(), String> {
        // An unreadable folder looks empty in a listing, and must not lose
        // its rows for it.
        if std::fs::read_dir(&dir).is_err() {
            return Ok(());
        }
        let photos = Playlist::from_dir(&dir).entries().to_vec();
        self.store.prune(&dir, &photos).map_err(|e| e.to_string())?;
        let untried = self
            .store
            .untried(&photos, &self.configs, photo_key)
            .map_err(|e| e.to_string())?;
        let (away, todo): (Vec<_>, Vec<_>) = untried
            .into_iter()
            .partition(|p| is_away(p, self.can_fetch));
        let _ = self.events.send(Event::Folder(Found {
            photos: photos.len(),
            todo,
            away: away.len(),
            changed,
            dir,
        }));
        Ok(())
    }
}

/// Whether reading `photo` would download it: a cloud drive's placeholder,
/// or a photo Apple Photos holds and can't send.
fn is_away(photo: &Path, can_fetch: bool) -> bool {
    if crate::apple_photos::is_stub(photo) {
        return !can_fetch;
    }
    std::fs::metadata(photo).is_ok_and(|m| is_placeholder(&m))
}

#[cfg(target_os = "macos")]
fn is_placeholder(meta: &std::fs::Metadata) -> bool {
    use std::os::macos::fs::MetadataExt;
    placeholder_flags(meta.st_flags())
}

/// SF_DATALESS from <sys/stat.h>: iCloud Drive and other File Provider
/// drives set it on a file whose contents are not here.
#[cfg(target_os = "macos")]
fn placeholder_flags(flags: u32) -> bool {
    const SF_DATALESS: u32 = 0x4000_0000;
    flags & SF_DATALESS != 0
}

/// OneDrive marks a file it would download on reading.
#[cfg(windows)]
fn is_placeholder(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
    meta.file_attributes() & FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS != 0
}

#[cfg(not(any(target_os = "macos", windows)))]
fn is_placeholder(_: &std::fs::Metadata) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::temp_folder;

    fn photo(dir: &Path, name: &str) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, b"x").unwrap();
        path
    }

    fn run(catalog: &Path, scope: Scope) -> Vec<Found> {
        let (tx, rx) = std::sync::mpsc::channel();
        walk(catalog, scope, true, &tx, &AtomicBool::new(false)).unwrap();
        drop(tx);
        rx.iter()
            .filter_map(|e| match e {
                Event::Folder(f) => Some(f),
                Event::Done(_) => None,
            })
            .collect()
    }

    fn todo(found: &[Found]) -> Vec<PathBuf> {
        found.iter().flat_map(|f| f.todo.clone()).collect()
    }

    #[test]
    fn a_walk_reaches_nested_folders_newest_name_first() {
        let root = temp_folder("walk-nested");
        let catalog = temp_folder("walk-nested-catalog");
        let old = photo(&root.join("2024/2024-01"), "a.jpg");
        let new = photo(&root.join("2025"), "b.jpg");
        photo(&root.join(".lightphotos"), "hidden.jpg");
        let found = run(&catalog, Scope::Roots(vec![root.clone()]));
        assert_eq!(todo(&found), [new, old]);
        let one = run(&catalog, Scope::Folder(root.join("2025")));
        assert_eq!(one.len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_back_up_does_not_loop() {
        let root = temp_folder("walk-loop");
        let catalog = temp_folder("walk-loop-catalog");
        let a = photo(&root.join("sub"), "a.jpg");
        std::os::unix::fs::symlink(&root, root.join("sub/up")).unwrap();
        assert_eq!(todo(&run(&catalog, Scope::Roots(vec![root]))), [a]);
    }

    #[test]
    fn a_missing_root_keeps_its_rows_and_a_deleted_photo_loses_its_row() {
        let base = temp_folder("walk-missing");
        let catalog = temp_folder("walk-missing-catalog");
        let (here, drive) = (base.join("here"), base.join("drive"));
        let (gone, away) = (photo(&here, "gone.jpg"), photo(&drive, "a.jpg"));
        let mut store = SearchStore::open(&catalog).unwrap();
        let config = Configs::open(&store, true).unwrap().vector.unwrap();
        for p in [&gone, &away] {
            store.put_vector(p, 1, config, &[1.0]).unwrap();
        }
        std::fs::remove_file(&gone).unwrap();
        std::fs::remove_dir_all(&drive).unwrap();
        run(&catalog, Scope::Roots(vec![drive, here]));
        let all = [gone, away.clone()];
        let (found, _) = store.vectors(&all, config, 1, |_| Some(1)).unwrap();
        assert_eq!(found, [(away, vec![1.0])]);
    }

    #[test]
    fn an_indexed_photo_is_not_found_again() {
        let root = temp_folder("walk-indexed");
        let catalog = temp_folder("walk-indexed-catalog");
        let (a, b) = (photo(&root, "a.jpg"), photo(&root, "b.jpg"));
        let mut store = SearchStore::open(&catalog).unwrap();
        let config = Configs::open(&store, true).unwrap().vector.unwrap();
        let key = photo_key(&a).unwrap();
        store.put_vector(&a, key, config, &[1.0]).unwrap();
        if let Some(labels) = Configs::open(&store, true).unwrap().labels {
            assert_eq!(
                todo(&run(&catalog, Scope::Folder(root.clone()))).len(),
                2,
                "one photo still lacks its labels"
            );
            store.put_labels(&a, key, labels, &[]).unwrap();
        }
        let found = run(&catalog, Scope::Roots(vec![root]));
        assert_eq!(found[0].photos, 2);
        assert_eq!(todo(&found), [b]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn only_a_file_whose_contents_are_elsewhere_is_a_placeholder() {
        assert!(placeholder_flags(0x4000_0000 | 0x20));
        assert!(!placeholder_flags(0x20));
        let here = photo(&temp_folder("walk-here"), "a.jpg");
        assert!(!is_away(&here, false));
    }

    #[cfg(all(target_os = "macos", feature = "apple-photos"))]
    #[test]
    fn a_search_counts_the_months_of_apple_photos_nobody_opened() {
        use crate::apple_photos::{kit, root, scan_library, sync_month};
        let _one = kit::only(&[("A/L0/001", "a.jpg", 20_000), ("B/L0/001", "b.jpg", 20_400)]);
        scan_library().unwrap();
        let roots = [root().unwrap().to_path_buf()];
        let listing = list_photos(&roots);
        assert_eq!((listing.photos.len(), listing.unopened_months), (0, 2));
        let library = crate::apple_photos::list_library().unwrap().unwrap();
        sync_month(&library.months()[0]).unwrap();
        let listing = list_photos(&roots);
        assert_eq!((listing.photos.len(), listing.unopened_months), (1, 1));
    }

    #[cfg(all(target_os = "macos", feature = "apple-photos"))]
    #[test]
    fn every_month_of_apple_photos_is_walked_only_with_permission() {
        use crate::apple_photos::{kit, root};
        let _one = kit::only(&[("A/L0/001", "a.jpg", 20_000), ("B/L0/001", "b.jpg", 20_400)]);
        let catalog = temp_folder("walk-apple");
        let root = root().unwrap().to_path_buf();
        std::fs::create_dir_all(&root).unwrap();
        kit::library().access = kit::Access::Denied;
        assert!(run(&catalog, Scope::Roots(vec![root.clone()])).is_empty());
        kit::library().access = kit::Access::Granted;
        let found = run(&catalog, Scope::Roots(vec![root.clone()]));
        assert_eq!(found.len(), 2);
        assert_eq!(list_photos(std::slice::from_ref(&root)).unopened_months, 0);
        assert!(found[0].dir > found[1].dir, "newest first");
        assert!(found.iter().all(|f| f.changed && f.todo.len() == 1));
        assert!(kit::library().downloads.is_empty());

        // A photo deleted after the library was listed stays gone.
        let library = crate::apple_photos::list_library().unwrap().unwrap();
        let doomed = found[1].todo[0].clone();
        assert!(crate::apple_photos::delete(std::slice::from_ref(&doomed)).unwrap());
        library.sync(&found[1].dir).unwrap();
        assert!(!doomed.exists());
    }
}
