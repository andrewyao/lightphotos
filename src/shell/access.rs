// SPDX-License-Identifier: MIT OR Apache-2.0

//! Reaching the user's folders from the App Sandbox. The Mac App Store build
//! may open only what the user picked, and only until it quits, so a saved
//! path is not enough to open a folder again. [`grants`] keeps a bookmark
//! beside each picked path that hands the access back at the next launch.
//! Every other build opens any path, and all of this does nothing there.

use std::path::Path;

#[cfg(all(target_os = "macos", feature = "app-store"))]
mod grants;

/// Whether this build runs in the App Sandbox.
pub(crate) const SANDBOXED: bool = cfg!(all(target_os = "macos", feature = "app-store"));

/// Whether `dir` is a folder this app can open. The sandbox still answers
/// `is_dir` for a folder it refuses to list, so there only listing tells.
pub(crate) fn reachable(dir: &Path) -> bool {
    dir.is_dir() && (!SANDBOXED || std::fs::read_dir(dir).is_ok())
}

/// Keep access to `path`, which the user just picked, for later launches.
pub(crate) fn remember(path: &Path) {
    #[cfg(all(target_os = "macos", feature = "app-store"))]
    grants::remember(path);
    #[cfg(not(all(target_os = "macos", feature = "app-store")))]
    let _ = path;
}

/// Take back the access kept by earlier launches. Call before anything
/// opens a saved path.
pub(crate) fn restore_all() {
    #[cfg(all(target_os = "macos", feature = "app-store"))]
    grants::restore_all();
}

/// [`reachable`], after trying again for a kept folder that couldn't be
/// reached at launch, such as one on a drive that is back.
pub(crate) fn regain(dir: &Path) -> bool {
    #[cfg(all(target_os = "macos", feature = "app-store"))]
    if !reachable(dir) {
        grants::regain(dir);
    }
    reachable(dir)
}
