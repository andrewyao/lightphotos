// SPDX-License-Identifier: MIT OR Apache-2.0

//! The mirror kept in step with the library: what the app calls, off the UI
//! thread. [`kit`] talks to Photos and [`mirror`] to the disk.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

pub(crate) use super::kit::Access;
use super::mirror::{self, Photo};
use super::{is_stub, kit, root};
use crate::decode::image_decode::DecodedImage;

/// The most the downloaded originals may take: a few hundred photos to step
/// back through. The least recently used go first; Photos can send them again.
/// Photos keeps an original it downloads too. On one disk the file here is a
/// clone of that, so it takes space of its own only once Photos drops its.
const MAX_ORIGINALS_BYTES: u64 = 1024 * 1024 * 1024;
/// Downloading this much more looks for originals to remove.
const EVICT_EVERY_BYTES: u64 = MAX_ORIGINALS_BYTES / 4;
/// An original used this recently stays, whatever the cap: an export or a
/// scoring run may still have to read it.
const IN_USE: Duration = Duration::from_secs(5 * 60);

const NO_ROOT: &str = "there is no settings folder to keep Apple Photos in";
const NOT_LISTED: &str = "this photo is no longer in Apple Photos";

/// Whether `dir` is a month of the mirror.
pub(crate) fn is_month(dir: &Path) -> bool {
    root().is_some_and(|r| mirror::month_name(r, dir).is_some())
}

/// Whether `dir` is a month whose photos have no files yet, since nobody
/// opened it and no walk reached it.
pub(crate) fn is_unopened_month(dir: &Path) -> bool {
    is_month(dir) && mirror::never_synced(dir)
}

/// Lists the library and makes a folder for each month in it. Returns the
/// mirror's top folder.
pub(crate) fn scan_library() -> Result<PathBuf, String> {
    let _one = LISTING.lock().unwrap_or_else(PoisonError::into_inner);
    let root = root().ok_or(NO_ROOT)?;
    mirror::assign_months(root, &kit::list()?)?;
    Ok(root.to_path_buf())
}

/// What [`sync_month`] did.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Synced {
    Changed,
    Same,
    NoAccess(Access),
}

/// One listing at a time, since each reads and rewrites the indexes.
static LISTING: Mutex<()> = Mutex::new(());

/// Asks the user for access if they were never asked. Blocks until they
/// answer.
pub(crate) fn ask_access() -> Access {
    kit::ask_access()
}

/// Whether Photos can be read. Never asks the user.
pub(crate) fn can_fetch() -> bool {
    kit::access() == Access::Granted
}

/// Raised once photos are deleted from the library through the app, so a
/// [`Library`] listed before doesn't bring their files back.
static DELETES: AtomicU64 = AtomicU64::new(0);

/// The library as listed at one moment, for bringing every month up to date
/// without listing it again for each.
pub(crate) struct Library {
    photos: Vec<(String, Option<SystemTime>)>,
    /// Each month's photos, as places in `photos`.
    months: HashMap<String, Vec<usize>>,
    deletes: u64,
}

/// Lists the library and makes a folder for each month in it. `None` without
/// permission.
pub(crate) fn list_library() -> Result<Option<Library>, String> {
    let _one = LISTING.lock().unwrap_or_else(PoisonError::into_inner);
    let root = root().ok_or(NO_ROOT)?;
    if !can_fetch() {
        return Ok(None);
    }
    let deletes = DELETES.load(Ordering::Relaxed);
    let photos = kit::list()?;
    let months = mirror::assign_months(root, &photos)?;
    Ok(Some(Library {
        photos,
        months,
        deletes,
    }))
}

impl Library {
    /// The months' folders, newest first and the undated last.
    pub(crate) fn months(&self) -> Vec<PathBuf> {
        let Some(root) = root() else {
            return Vec::new();
        };
        let mut names: Vec<&String> = self.months.keys().collect();
        names.sort_by_key(|m| (*m == mirror::UNDATED, std::cmp::Reverse(*m)));
        names.into_iter().map(|m| root.join(m)).collect()
    }

    /// Brings the month folder `dir` up to date. Other listings may run
    /// between two calls, so opening a month never waits for them all.
    pub(crate) fn sync(&self, dir: &Path) -> Result<Synced, String> {
        if DELETES.load(Ordering::Relaxed) != self.deletes {
            return sync_month(dir);
        }
        let _one = LISTING.lock().unwrap_or_else(PoisonError::into_inner);
        let month = month_of_mirror(dir)?;
        let here = self.months.get(&month).map_or(&[][..], Vec::as_slice);
        sync_listed(dir, &self.photos, here)
    }
}

fn month_of_mirror(dir: &Path) -> Result<String, String> {
    let root = root().ok_or(NO_ROOT)?;
    mirror::month_name(root, dir).ok_or_else(|| "not a month of Apple Photos".into())
}

/// Brings the month folder `dir` up to date. Without permission it does
/// nothing: Photos would answer with an empty library, and every photo would
/// leave the folder.
pub(crate) fn sync_month(dir: &Path) -> Result<Synced, String> {
    let _one = LISTING.lock().unwrap_or_else(PoisonError::into_inner);
    let root = root().ok_or(NO_ROOT)?;
    let month = month_of_mirror(dir)?;
    let access = kit::access();
    if access != Access::Granted {
        return Ok(Synced::NoAccess(access));
    }
    let library = kit::list()?;
    let mut months = mirror::assign_months(root, &library)?;
    let here = months.remove(&month).unwrap_or_default();
    sync_listed(dir, &library, &here)
}

/// Makes `dir` hold the photos at `here` in `library`. The caller holds
/// [`LISTING`].
fn sync_listed(
    dir: &Path,
    library: &[(String, Option<SystemTime>)],
    here: &[usize],
) -> Result<Synced, String> {
    let here: HashMap<String, _> = here
        .iter()
        .filter_map(|&i| library.get(i).cloned())
        .collect();
    // Photos takes milliseconds a photo to name a file, so only new ones
    // are asked.
    let mut names: HashMap<String, String> = mirror::month_index(dir)
        .into_iter()
        .map(|(name, id)| (id, name))
        .collect();
    let new: Vec<String> = here
        .keys()
        .filter(|id| !names.contains_key(*id))
        .cloned()
        .collect();
    names.extend(kit::file_names(&new)?);
    let photos: Vec<Photo> = here
        .into_iter()
        .filter_map(|(id, taken)| {
            let name = names.remove(&id)?;
            Some(Photo { id, name, taken })
        })
        .collect();
    Ok(match mirror::sync_files(dir, &photos)? {
        true => Synced::Changed,
        false => Synced::Same,
    })
}

/// Photos' own thumbnail of the stub at `path`, which needs no download. It
/// shows any edits made in Photos, unlike the original.
pub(crate) fn thumbnail(path: &Path, max_px: u32) -> Result<DecodedImage, String> {
    kit::thumbnail(&mirror::id_of(path).ok_or(NOT_LISTED)?, max_px)
}

/// Downloads the original of the photo at `path` if it isn't here. Blocks
/// until it is, so never on the UI thread. Two callers share one download.
pub(crate) fn ensure_local(path: &Path) -> Result<(), String> {
    static BUSY: Mutex<Option<HashSet<PathBuf>>> = Mutex::new(None);
    static DONE: Condvar = Condvar::new();
    struct Turn<'a>(&'a Path);
    impl Drop for Turn<'_> {
        fn drop(&mut self) {
            let mut busy = BUSY.lock().unwrap_or_else(PoisonError::into_inner);
            busy.get_or_insert_default().remove(self.0);
            DONE.notify_all();
        }
    }

    if !is_stub(path) {
        touch(path);
        return Ok(());
    }
    let mut busy = BUSY.lock().unwrap_or_else(PoisonError::into_inner);
    while !busy.get_or_insert_default().insert(path.to_path_buf()) {
        busy = DONE.wait(busy).unwrap_or_else(PoisonError::into_inner);
    }
    drop(busy);
    let _turn = Turn(path);
    // The caller waited for may have finished it.
    if !is_stub(path) {
        return Ok(());
    }
    let id = mirror::id_of(path).ok_or(NOT_LISTED)?;
    mirror::fill(path, |part| kit::download(&id, part))?;
    touch(path);
    static SINCE: AtomicU64 = AtomicU64::new(0);
    let len = std::fs::metadata(path).map_or(0, |m| m.len());
    if SINCE.fetch_add(len, Ordering::Relaxed).saturating_add(len) >= EVICT_EVERY_BYTES {
        SINCE.store(0, Ordering::Relaxed);
        evict();
    }
    Ok(())
}

/// Notes that the original at `path` is in use, so [`evict`] takes others
/// first.
pub(crate) fn touch(path: &Path) {
    if super::in_mirror(path) && !is_stub(path) {
        mirror::touch(path);
    }
}

/// Keeps the originals under their cap: at launch, and as downloads land.
pub(crate) fn evict() {
    let Some(root) = root().filter(|r| r.is_dir()) else {
        return;
    };
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
    let turned = mirror::evict_to(root, MAX_ORIGINALS_BYTES, IN_USE);
    if turned > 0 {
        eprintln!("[apple-photos] removed {turned} downloaded originals");
    }
}

/// Turns every downloaded original back into a stub.
#[cfg(test)]
pub(crate) fn evict_all() {
    if let Some(root) = root() {
        mirror::evict_to(root, 0, Duration::ZERO);
    }
}

/// Moves the photos at `paths` to Photos' Recently Deleted in one step, so
/// macOS asks the user once, and then removes their files here. `Ok(false)`
/// when the user said no.
pub(crate) fn delete(paths: &[PathBuf]) -> Result<bool, String> {
    let ids = paths
        .iter()
        .map(|p| mirror::id_of(p).ok_or_else(|| format!("{}: {NOT_LISTED}", p.display())))
        .collect::<Result<Vec<_>, _>>()?;
    if !kit::delete(&ids)? {
        return Ok(false);
    }
    DELETES.fetch_add(1, Ordering::Relaxed);
    for path in paths {
        if let Err(e) = crate::paths::remove_if_present(path) {
            // The next sync of the month removes it.
            eprintln!("[apple-photos] {}: {e}", path.display());
        }
    }
    Ok(true)
}

/// What [`send`] does to one photo.
#[derive(Clone, Debug)]
pub(crate) struct Change {
    pub(crate) path: PathBuf,
    /// A JPEG to show in place of the original, which Photos keeps.
    pub(crate) version: Option<PathBuf>,
    pub(crate) favorite: bool,
}

/// Makes all of `changes` in Photos in one step, or none of them.
pub(crate) fn send(changes: &[Change]) -> Result<(), String> {
    let changes = changes
        .iter()
        .map(|c| {
            Ok(kit::Edit {
                id: mirror::id_of(&c.path).ok_or(NOT_LISTED)?,
                version: c.version.clone(),
                favorite: c.favorite,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    kit::send(&changes)
}

/// How many of the photos at `paths` have edits made in Photos.
pub(crate) fn count_edited(paths: &[PathBuf]) -> Result<usize, String> {
    let ids: Vec<String> = paths.iter().filter_map(|p| mirror::id_of(p)).collect();
    if ids.is_empty() {
        return Ok(0);
    }
    kit::count_edited(&ids)
}
