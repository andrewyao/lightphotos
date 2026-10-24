// SPDX-License-Identifier: MIT OR Apache-2.0

//! Path helpers for file identity and export filenames.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// A stable identity for "same file" comparisons and map keys: the canonical
/// path, or the path as given when canonicalization fails (e.g. the file is gone).
pub fn normalize(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

pub fn export_stem(src: &Path) -> String {
    src.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "export".into())
}

/// The first free `<stem>.<ext>`, `<stem>-1.<ext>`, ... name, skipping names
/// in `existing` (already in `Exports/`) or `taken` (handed out earlier in this
/// batch). The wasm32 version of [`export_target`], since the browser has no
/// `Path::exists()`.
#[cfg(any(target_arch = "wasm32", test))]
pub fn export_name(
    stem: &str,
    ext: &str,
    existing: &HashSet<String>,
    taken: &HashSet<String>,
) -> String {
    let free = |name: &str| !existing.contains(name) && !taken.contains(name);
    let base = format!("{stem}.{ext}");
    if free(&base) {
        return base;
    }
    let mut n = 1u32;
    loop {
        let candidate = format!("{stem}-{n}.{ext}");
        if free(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

/// Drops the entries of `handles` that sit directly in `dir` and are not in
/// `listed`, which a fresh listing of `dir` just returned: what was deleted or
/// renamed outside the app. Entries of other folders stay. The browser keeps
/// its file and folder handles by path, and only a listing can tell it a file
/// is gone.
pub fn drop_unlisted_children<V>(
    handles: &mut std::collections::HashMap<PathBuf, V>,
    dir: &Path,
    listed: &HashSet<PathBuf>,
) {
    handles.retain(|path, _| path.parent() != Some(dir) || listed.contains(path));
}

/// The names [`export_target`] has handed out in one batch, which are not
/// on disk yet.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
pub struct TakenNames {
    /// Lowercased, since macOS and Windows treat `IMG_1.jpg` and `img_1.jpg`
    /// as one file.
    names: HashSet<String>,
    /// For each lowercased `<stem>.<ext>`, the `-n` to try next: everything
    /// below it is known to be taken, so a batch of same-named photos
    /// doesn't probe `-1`, `-2`, ... again for each one.
    next: std::collections::HashMap<String, u32>,
}

/// The first free `<stem>.<ext>`, `<stem>-1.<ext>`, ... path in `dest_dir`,
/// which it then adds to `taken`. Skips files on disk and names in `taken`
/// (handed out earlier in this batch, not yet written), so same-stem sources
/// like `photo.raw` and `photo.jpg` don't collide.
#[cfg(not(target_arch = "wasm32"))]
pub fn export_target(stem: &str, ext: &str, dest_dir: &Path, taken: &mut TakenNames) -> PathBuf {
    let base_name = format!("{stem}.{ext}");
    let base_key = base_name.to_lowercase();
    let base = dest_dir.join(&base_name);
    if !taken.names.contains(&base_key) && !base.exists() {
        taken.names.insert(base_key);
        return base;
    }
    let mut n = taken.next.get(&base_key).copied().unwrap_or(1);
    loop {
        let name = format!("{stem}-{n}.{ext}");
        let key = name.to_lowercase();
        let candidate = dest_dir.join(&name);
        if !taken.names.contains(&key) && !candidate.exists() {
            taken.names.insert(key);
            taken.next.insert(base_key, n.saturating_add(1));
            return candidate;
        }
        n = n.saturating_add(1);
    }
}

/// Why [`read_capped`] got no bytes. Neither names the file: the caller
/// says which file it read.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
pub enum CappedReadError {
    Io(std::io::Error),
    /// The file is longer than this many bytes.
    TooBig(usize),
}

#[cfg(not(target_arch = "wasm32"))]
impl std::fmt::Display for CappedReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CappedReadError::Io(e) => write!(f, "{e}"),
            CappedReadError::TooBig(max) => write!(f, "over the {max}-byte limit"),
        }
    }
}

/// `file`'s bytes, `None` when it is not there. Reads at most `max + 1`
/// bytes, so a huge file costs no more than the cap to refuse, and one that
/// is already over it costs nothing. Anything but a regular file, after
/// symlinks, is refused before it is opened, so a FIFO or a device can't
/// block or stream forever.
#[cfg(not(target_arch = "wasm32"))]
pub fn read_capped(file: &Path, max: usize) -> Result<Option<Vec<u8>>, CappedReadError> {
    use std::io::Read;
    match std::fs::metadata(file) {
        Ok(meta) if !meta.is_file() => {
            return Err(CappedReadError::Io(std::io::Error::other(
                "not a regular file",
            )))
        }
        Ok(meta) if meta.len() > u64::try_from(max).unwrap_or(u64::MAX) => {
            return Err(CappedReadError::TooBig(max))
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(CappedReadError::Io(e)),
    }
    let f = match std::fs::File::open(file) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(CappedReadError::Io(e)),
    };
    let mut bytes = Vec::new();
    f.take(u64::try_from(max).unwrap_or(u64::MAX).saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(CappedReadError::Io)?;
    if bytes.len() > max {
        return Err(CappedReadError::TooBig(max));
    }
    Ok(Some(bytes))
}

/// Errs when `dir`, or a folder above it up to the nearest `.lightphotos`,
/// is a symbolic link. The app makes `.lightphotos` and everything in it, so
/// a link there was planted by whoever prepared the photo folder, and a write
/// or delete through it would land wherever it points. A `dir` outside any
/// `.lightphotos` is not checked.
#[cfg(not(target_arch = "wasm32"))]
pub fn refuse_linked_sidecar_dir(dir: &Path) -> std::io::Result<()> {
    let sidecar_dir = std::ffi::OsStr::new(crate::sidecar::SIDECAR_DIR);
    let Some(top) = dir
        .ancestors()
        .position(|a| a.file_name() == Some(sidecar_dir))
    else {
        return Ok(());
    };
    for folder in dir.ancestors().take(top.saturating_add(1)) {
        if std::fs::symlink_metadata(folder).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(std::io::Error::other(format!(
                "{} is a symbolic link",
                folder.display()
            )));
        }
    }
    Ok(())
}

/// Make `dir` and the folders above it that are missing, but never the
/// photo folder a `.lightphotos` in it belongs to: a folder deleted or
/// unplugged while the app works in it stays gone, and the write fails.
/// A `dir` outside any `.lightphotos` is made as `create_dir_all` makes it.
#[cfg(not(target_arch = "wasm32"))]
pub fn create_sidecar_dir(dir: &Path) -> std::io::Result<()> {
    let sidecar_dir = std::ffi::OsStr::new(crate::sidecar::SIDECAR_DIR);
    let photos = dir
        .ancestors()
        .find(|a| a.file_name() == Some(sidecar_dir))
        .and_then(Path::parent);
    if let Some(photos) = photos {
        if !photos.as_os_str().is_empty() && !photos.is_dir() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("{} is gone", photos.display()),
            ));
        }
    }
    std::fs::create_dir_all(dir)
}

/// [`refuse_linked_sidecar_dir`] for the folder `file` is in.
#[cfg(not(target_arch = "wasm32"))]
fn refuse_linked_parent(file: &Path) -> std::io::Result<()> {
    file.parent().map_or(Ok(()), refuse_linked_sidecar_dir)
}

/// [`write_atomic`], creating `file`'s directory first.
#[cfg(not(target_arch = "wasm32"))]
pub fn write_atomic_in_dir(file: &Path, bytes: &[u8]) -> std::io::Result<()> {
    write_atomic_in_dir_impl(file, bytes, false)
}

/// [`write_atomic_in_dir`] that flushes the data to disk before and after the
/// rename, so a power loss can't surface the new name over stale or empty
/// blocks. For user-authored data with no second copy (sidecars, group files,
/// the presets library). It costs a disk barrier per write, so it is only for
/// writers that already run off the UI thread or at human-click rate, never
/// the per-frame session file.
#[cfg(not(target_arch = "wasm32"))]
pub fn write_atomic_in_dir_durable(file: &Path, bytes: &[u8]) -> std::io::Result<()> {
    write_atomic_in_dir_impl(file, bytes, true)
}

#[cfg(not(target_arch = "wasm32"))]
fn write_atomic_in_dir_impl(file: &Path, bytes: &[u8], durable: bool) -> std::io::Result<()> {
    let parent = file
        .parent()
        .ok_or_else(|| std::io::Error::other("path has no parent"))?;
    refuse_linked_sidecar_dir(parent)?;
    create_sidecar_dir(parent)?;
    write_atomic_then(file, bytes, None, durable, || Ok(()))
}

/// Remove `file`. A file that is already gone counts as removed.
#[cfg(not(target_arch = "wasm32"))]
pub fn remove_if_present(file: &Path) -> std::io::Result<()> {
    refuse_linked_parent(file)?;
    match std::fs::remove_file(file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// Write `bytes` to `dest` through a sibling temp file and a rename, so a crash
/// never leaves a partial file. The temp file is opened with `create_new`,
/// which refuses any existing name, a symlink included. A folder someone else
/// prepared can plant a link at a temp name, and a plain write would follow it
/// and overwrite whatever it points at.
///
/// `mode` sets the Unix permission bits of the new file (`0o600` for a file
/// only its owner may read), less the umask. The temp file is created with
/// them, so the content is never readable more widely, and the rename
/// replaces whatever bits `dest` had. `None` gives the default (`0o666` less
/// the umask). Ignored off Unix.
#[cfg(not(target_arch = "wasm32"))]
pub fn write_atomic(dest: &Path, bytes: &[u8], mode: Option<u32>) -> std::io::Result<()> {
    write_atomic_then(dest, bytes, mode, false, || Ok(()))
}

/// [`write_atomic`], running `before` once the temp file is written and
/// before it is renamed over `dest`. A failure in `before` removes the temp
/// file and leaves `dest` as it was.
///
/// `durable` flushes the temp file's data to disk before the rename, and the
/// parent directory after it on Unix, so a power loss never surfaces the new
/// name over blocks the data had not reached yet. It costs a disk barrier, so
/// pass it only off the UI thread or at human-click rate.
#[cfg(not(target_arch = "wasm32"))]
pub fn write_atomic_then(
    dest: &Path,
    bytes: &[u8],
    mode: Option<u32>,
    durable: bool,
    before: impl FnOnce() -> std::io::Result<()>,
) -> std::io::Result<()> {
    use std::io::Write;
    write_atomic_with(dest, mode, durable, |file| file.write_all(bytes), before)
}

/// [`write_atomic_then`] for content too large to hold in memory: `fill`
/// streams it into the temp file. An error from `fill` removes the temp file
/// and leaves `dest` as it was.
#[cfg(not(target_arch = "wasm32"))]
pub fn write_atomic_with(
    dest: &Path,
    mode: Option<u32>,
    durable: bool,
    fill: impl FnOnce(&mut std::fs::File) -> std::io::Result<()>,
    before: impl FnOnce() -> std::io::Result<()>,
) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(0);

    refuse_linked_parent(dest)?;
    let mut attempts = 0;
    let (tmp, mut file) = loop {
        let mut name = dest.as_os_str().to_os_string();
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        name.push(format!(".{}-{n}.tmp", std::process::id()));
        let tmp = PathBuf::from(name);
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        if let Some(mode) = mode {
            std::os::unix::fs::OpenOptionsExt::mode(&mut opts, mode);
        }
        #[cfg(not(unix))]
        let _ = mode;
        match opts.open(&tmp) {
            Ok(file) => break (tmp, file),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempts < 100 => {
                attempts += 1;
            }
            Err(e) => return Err(e),
        }
    };
    let written = fill(&mut file).and_then(|()| {
        // Flush the data before the rename so the final name never surfaces
        // over blocks the write had not reached on a power loss.
        if durable {
            file.sync_all()?;
        }
        drop(file);
        before()?;
        std::fs::rename(&tmp, dest)
    });
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    } else if durable {
        // Best effort: persist the directory entry the rename created, so the
        // new name itself survives a power loss. A failure here only risks the
        // rename not being durable yet, not the data, so it is not reported.
        #[cfg(unix)]
        if let Some(parent) = dest.parent() {
            if let Ok(dir) = std::fs::File::open(parent) {
                let _ = dir.sync_all();
            }
        }
    }
    written
}

/// The file a [`write_atomic`] temp name was writing, or `name` itself when it
/// has no `.<pid>-<n>` suffix. `name` has its `.tmp` already stripped.
#[cfg(not(target_arch = "wasm32"))]
pub fn atomic_tmp_target(name: &str) -> &str {
    match name.rsplit_once('.') {
        Some((target, tag))
            if tag.split_once('-').is_some_and(|(pid, n)| {
                !pid.is_empty()
                    && !n.is_empty()
                    && pid.bytes().all(|b| b.is_ascii_digit())
                    && n.bytes().all(|b| b.is_ascii_digit())
            }) =>
        {
            target
        }
        _ => name,
    }
}

/// `path` with its links resolved, though its tail need not exist yet:
/// the deepest part that exists, resolved, then the rest as plain names.
/// `None` for a relative path, one with a `..`, or one through a part that
/// exists but does not resolve (a link to nothing yet, which a write would
/// follow out, or a part we may not read).
#[cfg(not(target_arch = "wasm32"))]
pub fn resolve(path: &Path) -> Option<PathBuf> {
    use std::path::Component;
    if !path.is_absolute() || path.components().any(|c| c == Component::ParentDir) {
        return None;
    }
    let mut tail = Vec::new();
    let mut existing = path;
    let base = loop {
        if let Ok(real) = existing.canonicalize() {
            break real;
        }
        if existing.symlink_metadata().is_ok() {
            return None;
        }
        tail.push(existing.file_name()?);
        existing = existing.parent()?;
    };
    Some(tail.iter().rev().fold(base, |p, name| p.join(name)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A write into the `.lightphotos` of a photo folder that is gone fails
    /// and does not make the folder again.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_sidecar_write_never_makes_a_gone_folder_again() {
        let gone = std::env::temp_dir().join(format!("lp-gone-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&gone);
        let file = gone
            .join(crate::sidecar::SIDECAR_DIR)
            .join("groups")
            .join("g.json");
        let wrote = write_atomic_in_dir(&file, b"{}");
        let made = gone.exists();
        let _ = std::fs::remove_dir_all(&gone);
        assert!(wrote.is_err());
        assert!(!made, "the gone folder was made again");
    }

    /// A durable write stores the exact bytes, replaces an existing file, and
    /// leaves no temp file behind. (The fsync itself can't be observed from a
    /// test; a crash-after-rename simulation needs a power cut.)
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_durable_write_lands_the_bytes_and_leaves_no_temp() {
        let dir = std::env::temp_dir().join(format!("lp-durable-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("record");

        write_atomic_in_dir_durable(&file, b"first").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"first");
        write_atomic_in_dir_durable(&file, b"second-and-longer").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"second-and-longer");

        let names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(
            names,
            [std::ffi::OsStr::new("record")],
            "only the final file remains"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn resolve_follows_links_and_refuses_dot_dot() {
        let root = std::env::temp_dir().join(format!("lp-resolve-{}", std::process::id()));
        let outside = root.with_extension("outside");
        std::fs::create_dir_all(root.join("Exports")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
        let real = root.canonicalize().unwrap();
        let real_out = outside.canonicalize().unwrap();

        assert_eq!(resolve(&root.join("Exports")), Some(real.join("Exports")));
        assert_eq!(
            resolve(&root.join("new/deeper")),
            Some(real.join("new/deeper")),
            "need not exist"
        );
        assert_eq!(
            resolve(&root.join("link/new")),
            Some(real_out.join("new")),
            "a link out"
        );
        assert_eq!(resolve(&root.join("../outside")), None);
        assert_eq!(resolve(Path::new("Exports")), None, "relative");
        std::os::unix::fs::symlink(outside.join("missing"), root.join("dangling")).unwrap();
        assert_eq!(
            resolve(&root.join("dangling/new")),
            None,
            "a link to nothing yet"
        );

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[cfg(unix)]
    #[test]
    fn a_capped_read_refuses_what_is_not_a_regular_file() {
        assert!(read_capped(Path::new("/dev/null"), 16).is_err());
        assert!(read_capped(&std::env::temp_dir(), 16).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn nothing_is_written_or_deleted_through_a_linked_sidecar_dir() {
        let dir = std::env::temp_dir().join(format!("lp-linked-sidecars-{}", std::process::id()));
        let elsewhere = dir.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("keep"), b"x").unwrap();
        let side = dir.join("photos").join(crate::sidecar::SIDECAR_DIR);
        std::fs::create_dir_all(side.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &side).unwrap();

        assert!(write_atomic(&side.join("a.xmp"), b"x", None).is_err());
        assert!(write_atomic_in_dir(&side.join("groups").join("g.json"), b"x").is_err());
        assert!(remove_if_present(&side.join("keep")).is_err());
        let left: Vec<_> = std::fs::read_dir(&elsewhere)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left, ["keep"]);

        // A link above the photo folder is the user's own and still works.
        let linked_photos = dir.join("linked-photos");
        std::os::unix::fs::symlink(dir.join("photos"), &linked_photos).unwrap();
        std::fs::remove_file(&side).unwrap();
        let real = linked_photos
            .join(crate::sidecar::SIDECAR_DIR)
            .join("a.xmp");
        assert!(write_atomic_in_dir(&real, b"x").is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A mode given to `write_atomic` holds even over a file that was
    /// readable by everyone.
    #[cfg(unix)]
    #[test]
    fn write_atomic_gives_the_new_file_its_mode() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("lp-write-mode-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("key");
        write_atomic(&path, b"old", Some(0o644)).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

        write_atomic(&path, b"new", Some(0o600)).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(mode & 0o777, 0o600);
    }

    /// A sparse file claims its length without the disk to back it, so the
    /// cap must hold without reading the file.
    #[test]
    fn a_capped_read_refuses_a_file_over_the_cap() {
        let file = std::env::temp_dir().join(format!("lp-read-capped-{}", std::process::id()));
        std::fs::File::create(&file)
            .and_then(|f| f.set_len(4 << 30))
            .unwrap();
        let read = read_capped(&file, 1 << 20);
        let _ = std::fs::remove_file(&file);
        assert!(matches!(read, Err(CappedReadError::TooBig(_))), "{read:?}");
    }

    #[test]
    fn a_listing_drops_the_handles_of_files_it_no_longer_holds() {
        let mut handles: std::collections::HashMap<PathBuf, u8> = [
            ("/Trip/a.jpg", 1),
            ("/Trip/gone.jpg", 2),
            ("/Trip/Day2/b.jpg", 3),
            ("/Other/gone.jpg", 4),
        ]
        .into_iter()
        .map(|(p, v)| (PathBuf::from(p), v))
        .collect();
        let listed: HashSet<PathBuf> = [PathBuf::from("/Trip/a.jpg")].into();

        drop_unlisted_children(&mut handles, Path::new("/Trip"), &listed);

        let mut kept: Vec<_> = handles.keys().map(|p| p.display().to_string()).collect();
        kept.sort();
        assert_eq!(
            kept,
            ["/Other/gone.jpg", "/Trip/Day2/b.jpg", "/Trip/a.jpg"],
            "only the listed folder's children, and only the missing ones, go"
        );
    }

    #[test]
    fn export_name_avoids_existing_and_taken() {
        let mut existing = HashSet::new();
        let taken = HashSet::new();
        assert_eq!(
            export_name("DSC_1000", "jpg", &existing, &taken),
            "DSC_1000.jpg"
        );

        existing.insert("DSC_1000.jpg".to_string());
        assert_eq!(
            export_name("DSC_1000", "jpg", &existing, &taken),
            "DSC_1000-1.jpg"
        );
        assert_eq!(
            export_name("DSC_1000", "png", &existing, &taken),
            "DSC_1000.png",
            "another format's name is free"
        );

        let mut taken = HashSet::new();
        taken.insert("DSC_1000-1.jpg".to_string());
        assert_eq!(
            export_name("DSC_1000", "jpg", &existing, &taken),
            "DSC_1000-2.jpg"
        );
    }

    #[test]
    fn export_target_avoids_clobbering_existing_files() {
        let dir = std::env::temp_dir().join(format!("iv-paths-test-{}", std::process::id()));
        let out = dir.join("Exports");
        std::fs::create_dir_all(&out).unwrap();

        assert_eq!(
            export_target("photo", "jpg", &out, &mut TakenNames::default()),
            out.join("photo.jpg")
        );

        std::fs::write(out.join("photo.jpg"), b"x").unwrap();
        assert_eq!(
            export_target("photo", "jpg", &out, &mut TakenNames::default()),
            out.join("photo-1.jpg")
        );

        // `taken` reserves names that aren't on disk yet.
        let mut taken = TakenNames::default();
        let first = export_target("photo", "jpg", &out, &mut taken);
        let second = export_target("photo", "jpg", &out, &mut taken);
        assert_eq!(first, out.join("photo-1.jpg"));
        assert_eq!(second, out.join("photo-2.jpg"));

        std::fs::remove_dir_all(&dir).ok();
    }

    /// `IMG_0001.CR3` and `img_0001.jpg` in one batch are one file name on
    /// macOS and Windows, so the second must not take the first's.
    #[test]
    fn export_target_treats_names_that_differ_only_in_case_as_taken() {
        let out = std::env::temp_dir().join(format!("iv-paths-case-{}", std::process::id()));
        std::fs::create_dir_all(&out).unwrap();
        let mut taken = TakenNames::default();

        let first = export_target("IMG_0001", "jpg", &out, &mut taken);
        let second = export_target("img_0001", "jpg", &out, &mut taken);
        assert_eq!(first, out.join("IMG_0001.jpg"));
        assert_eq!(second, out.join("img_0001-1.jpg"));

        std::fs::remove_dir_all(&out).ok();
    }

    /// A template with no `{name}` gives every photo the same stem. Picking
    /// each destination must not probe every suffix below it again.
    #[test]
    fn export_target_picks_a_batch_of_one_stem_in_linear_time() {
        let out = std::env::temp_dir().join(format!("iv-paths-batch-{}", std::process::id()));
        std::fs::create_dir_all(&out).unwrap();
        let mut taken = TakenNames::default();

        let started = std::time::Instant::now();
        let picked: Vec<PathBuf> = (0..3000)
            .map(|_| export_target("Vacation", "jpg", &out, &mut taken))
            .collect();
        let elapsed = started.elapsed();

        assert_eq!(picked[0], out.join("Vacation.jpg"));
        assert_eq!(picked[2999], out.join("Vacation-2999.jpg"));
        // Probing every lower suffix each time is about 4.5 million stats.
        assert!(
            elapsed < std::time::Duration::from_secs(2),
            "3000 destinations took {elapsed:?}"
        );

        std::fs::remove_dir_all(&out).ok();
    }

    #[test]
    #[cfg(unix)]
    fn write_atomic_never_writes_through_a_planted_symlink() {
        let dir = std::env::temp_dir().join(format!("lp-atomic-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let victim = dir.join("victim");
        std::fs::write(&victim, b"precious").unwrap();
        let dest = dir.join("IMG_1.JPG.xmp");

        let mut planted = vec![dir.join("IMG_1.JPG.xmp.tmp")];
        planted.extend(
            (0..64).map(|n| dir.join(format!("IMG_1.JPG.xmp.{}-{n}.tmp", std::process::id()))),
        );
        for link in &planted {
            std::os::unix::fs::symlink(&victim, link).unwrap();
        }

        write_atomic(&dest, b"{}", None).unwrap();
        assert_eq!(std::fs::read(&victim).unwrap(), b"precious");
        assert_eq!(std::fs::read(&dest).unwrap(), b"{}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn atomic_tmp_target_strips_only_the_write_atomic_tag() {
        assert_eq!(atomic_tmp_target("a.thumb.jpg.123-4"), "a.thumb.jpg");
        assert_eq!(atomic_tmp_target("a.thumb.jpg"), "a.thumb.jpg");
        assert_eq!(atomic_tmp_target("a.thumb.jpg.12-"), "a.thumb.jpg.12-");
        assert_eq!(atomic_tmp_target("a.thumb.jpg.x-4"), "a.thumb.jpg.x-4");
    }
}
