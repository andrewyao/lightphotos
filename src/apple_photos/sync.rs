// SPDX-License-Identifier: MIT OR Apache-2.0

//! The mirror kept in step with the library: what the app calls, off the UI
//! thread. [`kit`] talks to Photos and [`mirror`] to the disk.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, PoisonError};

pub(crate) use super::kit::Access;
use super::mirror::{self, Photo};
use super::{is_stub, kit, root};
use crate::decode::image_decode::DecodedImage;

/// The most the downloaded originals may take. The least recently used go
/// first; Photos can send them again.
const MAX_ORIGINALS_BYTES: u64 = 20 * 1024 * 1024 * 1024;

const NO_ROOT: &str = "there is no settings folder to keep Apple Photos in";
const NOT_LISTED: &str = "this photo is no longer in Apple Photos";

/// Whether `dir` is a month of the mirror.
pub(crate) fn is_month(dir: &Path) -> bool {
    root().is_some_and(|r| mirror::month_name(r, dir).is_some())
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

/// Brings the month folder `dir` up to date. Without permission it does
/// nothing: Photos would answer with an empty library, and every photo would
/// leave the folder.
pub(crate) fn sync_month(dir: &Path) -> Result<Synced, String> {
    let _one = LISTING.lock().unwrap_or_else(PoisonError::into_inner);
    let root = root().ok_or(NO_ROOT)?;
    let month = mirror::month_name(root, dir).ok_or("not a month of Apple Photos")?;
    let access = kit::access();
    if access != Access::Granted {
        return Ok(Synced::NoAccess(access));
    }
    let library = kit::list()?;
    let mut months = mirror::assign_months(root, &library)?;
    let here: HashMap<String, _> = months
        .remove(&month)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|i| library.get(i).cloned())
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
    mirror::fill(path, |part| kit::download(&id, part))
}

/// Keeps the originals under their cap. Call at launch, before a folder
/// opens.
pub(crate) fn evict() {
    let Some(root) = root().filter(|r| r.is_dir()) else {
        return;
    };
    let turned = mirror::evict_to(root, MAX_ORIGINALS_BYTES);
    if turned > 0 {
        eprintln!("[apple-photos] removed {turned} downloaded originals");
    }
}

/// Turns every downloaded original back into a stub.
#[cfg(test)]
pub(crate) fn evict_all() {
    if let Some(root) = root() {
        mirror::evict_to(root, 0);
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
