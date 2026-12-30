// SPDX-License-Identifier: MIT OR Apache-2.0

//! Apple Photos as a folder. The app keys everything by file path, so the
//! library is mirrored into a folder the app owns ([`mirror`]): one folder a
//! month, and in it one file a photo. The file is an empty stub until the
//! photo's original is needed, when [`ensure_local`] downloads it over the
//! stub. Ratings and edits are sidecars beside it, as in any folder, and
//! nothing here changes the library but [`kit::delete`] and [`kit::send`].
//!
//! PhotoKit needs the bundle `scripts/make-dmg.sh` makes, so all of it is
//! behind the `apple-photos` feature. The path tests below are in every
//! build, so a catalog that lists the mirror behaves the same in each.

use std::path::Path;
#[cfg(target_os = "macos")]
use std::{path::PathBuf, sync::OnceLock};

#[cfg(all(target_os = "macos", feature = "app-store", feature = "apple-photos"))]
compile_error!("the App Store build leaves Apple Photos out");

#[cfg(all(target_os = "macos", feature = "apple-photos", not(test)))]
pub(crate) mod kit;
#[cfg(all(target_os = "macos", feature = "apple-photos"))]
#[cfg(test)]
#[path = "fake.rs"]
pub(crate) mod kit;
#[cfg(all(target_os = "macos", feature = "apple-photos"))]
mod mirror;
#[cfg(all(target_os = "macos", feature = "apple-photos"))]
mod sync;

#[cfg(all(target_os = "macos", feature = "apple-photos"))]
pub(crate) use sync::{
    ask_access, can_fetch, count_edited, delete, ensure_local, evict, is_month, is_unopened_month,
    list_library, scan_library, send, sync_month, thumbnail, touch, Access, Change, Synced,
};

#[cfg(all(target_os = "macos", feature = "apple-photos"))]
#[cfg(test)]
pub(crate) use sync::evict_all;

/// The mirror's folder name, which the folder tree shows.
#[cfg(target_os = "macos")]
const ROOT_NAME: &str = "Apple Photos";

/// The mirror's top folder, or `None` with no settings folder to put it in.
#[cfg(target_os = "macos")]
pub(crate) fn root() -> Option<&'static Path> {
    static ROOT: OnceLock<Option<PathBuf>> = OnceLock::new();
    ROOT.get_or_init(|| {
        // A test must never touch the developer's own mirror.
        let dir = if cfg!(test) {
            std::env::temp_dir().join(format!("lp-apple-photos-{}", std::process::id()))
        } else {
            crate::persist::prefs::config_dir()?
        };
        Some(dir.join(ROOT_NAME))
    })
    .as_deref()
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn root() -> Option<&'static Path> {
    None
}

/// Whether `path` is in the mirror.
pub(crate) fn in_mirror(path: &Path) -> bool {
    root().is_some_and(|r| path.starts_with(r))
}

/// Whether `path` is a photo whose original isn't on this Mac.
pub(crate) fn is_stub(path: &Path) -> bool {
    in_mirror(path) && std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() == 0)
}

/// The length a cache keys `path` by. A stub, its original and the stub it
/// may become again are one photo with one modified time, so they share a
/// key, and an entry outlives both a download and an eviction.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn cache_len(path: &Path, len: u64) -> u64 {
    if in_mirror(path) {
        0
    } else {
        len
    }
}

/// `path`'s file name as the user knows it: without the tag the mirror adds
/// to tell same-named photos apart.
pub(crate) fn display_name(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_string_lossy().into_owned();
    if !in_mirror(path) {
        return Some(name);
    }
    let plain = name.rsplit_once('.').and_then(|(stem, ext)| {
        let (stem, tag) = stem.rsplit_once('_')?;
        let is_tag = matches!(tag.len(), 8 | 16) && tag.bytes().all(|b| b.is_ascii_hexdigit());
        is_tag.then(|| format!("{stem}.{ext}"))
    });
    Some(plain.unwrap_or(name))
}

/// Whether Apple Photos can send this build a picture. Never asks the user.
#[cfg(not(all(target_os = "macos", feature = "apple-photos")))]
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn can_fetch() -> bool {
    false
}

/// What this build says when it meets a stub it can't fill.
#[cfg(not(all(target_os = "macos", feature = "apple-photos")))]
pub(crate) fn ensure_local(path: &Path) -> Result<(), String> {
    if is_stub(path) {
        return Err("this build of LightPhotos can't download from Apple Photos".into());
    }
    Ok(())
}
