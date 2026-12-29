// SPDX-License-Identifier: MIT OR Apache-2.0

//! The mirror folder's files, with no PhotoKit in it. A month folder holds
//! `<name>_<id tag>.<ext>` files and an index from file name to photo
//! identifier. The tag comes from the identifier alone, so a lost index is
//! rebuilt with the same names and a sidecar never moves to another photo.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::decode::image_decode::is_image_extension;

/// In the root, photo identifier to month; in a month, file name to photo
/// identifier. Hidden, so no listing shows it.
const INDEX: &str = ".apple-photos.json";
/// Room for a library of a few hundred thousand photos.
const MAX_INDEX_BYTES: usize = 64 * 1024 * 1024;
const MAX_ID_BYTES: usize = 256;
/// File systems stop at 255 bytes a name, and a sidecar's or a thumbnail's
/// name adds up to about 40 to the photo's.
const MAX_STEM_BYTES: usize = 120;
const TAG_LEN: usize = 8;
/// The month of a photo with no date.
pub(super) const UNDATED: &str = "Undated";

/// A photo as a month lists it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Photo {
    pub(crate) id: String,
    /// The original's own file name, from Photos.
    pub(crate) name: String,
    pub(crate) taken: Option<SystemTime>,
}

/// The first characters of `id`, which starts with a UUID; a hash of it for
/// any other shape.
fn tag(id: &str) -> String {
    match id.get(..TAG_LEN) {
        Some(t) if t.bytes().all(|b| b.is_ascii_hexdigit()) => t.to_ascii_uppercase(),
        _ => hashed_tag(id),
    }
}

fn hashed_tag(id: &str) -> String {
    let mut h = crate::hash::Fnv1a::new();
    h.write(id.as_bytes());
    format!("{:016X}", h.finish())
}

/// The mirror's file name for a photo Photos calls `original`, or `None`
/// for a kind of file the app doesn't open.
fn file_name(original: &str, tag: &str) -> Option<String> {
    if !is_image_extension(Path::new(original)) {
        return None;
    }
    let (stem, ext) = original.rsplit_once('.')?;
    let mut clean: String = stem
        .chars()
        .map(|c| {
            if c.is_control() || "/\\:".contains(c) {
                '-'
            } else {
                c
            }
        })
        .collect();
    while clean.len() > MAX_STEM_BYTES {
        clean.pop();
    }
    let clean = clean.trim_start_matches('.');
    let clean = if clean.is_empty() { "Photo" } else { clean };
    Some(format!("{clean}_{tag}.{ext}"))
}

/// `name` is one plain, visible photo file name, so joining it to a folder
/// stays in the folder.
fn is_photo_name(name: &str) -> bool {
    let path = Path::new(name);
    let mut parts = path.components();
    matches!((parts.next(), parts.next()), (Some(Component::Normal(p)), None) if p == name)
        && !name.starts_with('.')
        && is_image_extension(path)
}

/// `2026/2026-12`, in this Mac's time zone, or [`UNDATED`].
pub(super) fn month_of(taken: Option<SystemTime>) -> String {
    use chrono::Datelike;
    let Some(secs) = taken.map(unix_secs) else {
        return UNDATED.to_string();
    };
    match chrono::DateTime::from_timestamp(secs, 0) {
        Some(utc) => {
            let t = utc.with_timezone(&chrono::Local);
            format!("{0:04}/{0:04}-{1:02}", t.year(), t.month())
        }
        None => UNDATED.to_string(),
    }
}

fn unix_secs(t: SystemTime) -> i64 {
    match t.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_secs()).unwrap_or(i64::MAX),
        Err(e) => i64::try_from(e.duration().as_secs()).map_or(i64::MIN, |s| -s),
    }
}

/// A folder [`month_of`] could have named, so an index can't point a sync
/// outside the mirror.
pub(super) fn is_month_name(month: &str) -> bool {
    let digits = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
    month == UNDATED
        || month.split_once('/').is_some_and(|(year, rest)| {
            digits(year, 4)
                && rest
                    .split_once('-')
                    .is_some_and(|(y, m)| y == year && digits(m, 2))
        })
}

fn read_index(dir: &Path) -> BTreeMap<String, String> {
    let file = dir.join(INDEX);
    let bytes = match crate::paths::read_capped(&file, MAX_INDEX_BYTES) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return BTreeMap::new(),
        Err(e) => {
            eprintln!("[apple-photos] {}: {e}", file.display());
            return BTreeMap::new();
        }
    };
    serde_json::from_slice(&bytes).unwrap_or_else(|e| {
        eprintln!("[apple-photos] {} is rebuilt: {e}", file.display());
        BTreeMap::new()
    })
}

fn write_index(dir: &Path, index: &BTreeMap<String, String>) -> Result<(), String> {
    let json = serde_json::to_vec(index).map_err(|e| e.to_string())?;
    crate::paths::write_atomic(&dir.join(INDEX), &json, None).map_err(|e| in_dir(dir, &e))
}

fn in_dir(dir: &Path, e: &std::io::Error) -> String {
    format!("{}: {e}", dir.display())
}

/// File name to photo identifier in the month folder `dir`. What the index
/// says is checked, since anything can write the file.
pub(super) fn month_index(dir: &Path) -> BTreeMap<String, String> {
    let mut index = read_index(dir);
    index.retain(|name, id| is_photo_name(name) && !id.is_empty() && id.len() <= MAX_ID_BYTES);
    index
}

/// Whether the month folder `dir` was never brought up to date, so its photos
/// have no files yet.
pub(super) fn never_synced(dir: &Path) -> bool {
    !dir.join(INDEX).exists()
}

/// The identifier of the photo at `path`.
pub(super) fn id_of(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    month_index(path.parent()?).remove(name)
}

/// Gives each photo in `library` its month, makes the months' folders, and
/// returns the photos by month. A photo keeps the month it was first seen
/// in, since its edits are there.
pub(super) fn assign_months(
    root: &Path,
    library: &[(String, Option<SystemTime>)],
) -> Result<HashMap<String, Vec<usize>>, String> {
    std::fs::create_dir_all(root).map_err(|e| in_dir(root, &e))?;
    let mut homes = read_index(root);
    homes.retain(|_, month| is_month_name(month));
    if homes.is_empty() {
        homes = homes_on_disk(root);
    }
    let known = homes.len();
    let mut months: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, (id, taken)) in library.iter().enumerate() {
        let month = homes
            .entry(id.clone())
            .or_insert_with(|| month_of(*taken))
            .clone();
        months.entry(month).or_default().push(i);
    }
    for month in months.keys() {
        let dir = root.join(month);
        std::fs::create_dir_all(&dir).map_err(|e| in_dir(&dir, &e))?;
    }
    if homes.len() != known || !root.join(INDEX).exists() {
        write_index(root, &homes)?;
    }
    Ok(months)
}

/// Photo identifier to month, from the months' own indexes: the root's
/// index again after it is lost.
fn homes_on_disk(root: &Path) -> BTreeMap<String, String> {
    let subdirs = |dir: &Path| crate::navigation::list_subdirs(dir);
    let mut homes = BTreeMap::new();
    for year in subdirs(root) {
        for dir in subdirs(&year).into_iter().chain([year]) {
            let Some(month) = month_name(root, &dir) else {
                continue;
            };
            homes.extend(
                month_index(&dir)
                    .into_values()
                    .map(|id| (id, month.clone())),
            );
        }
    }
    homes
}

/// The month `dir` holds, or `None` when it isn't a month folder.
pub(super) fn month_name(root: &Path, dir: &Path) -> Option<String> {
    let month = dir.strip_prefix(root).ok()?.to_str()?;
    is_month_name(month).then(|| month.to_string())
}

/// Makes the month folder `dir` list exactly `photos`: a stub for each new
/// one, and no file for each the index knows that has left the library. The
/// sidecar and the index entry of one that left stay, so a photo that comes
/// back has its edits. Returns whether the listing changed.
pub(super) fn sync_files(dir: &Path, photos: &[Photo]) -> Result<bool, String> {
    let mut index = month_index(dir);
    let before = index.clone();
    let mut name_of: HashMap<String, String> = index
        .iter()
        .map(|(n, id)| (id.clone(), n.clone()))
        .collect();
    let mut changed = false;
    let mut listed: HashSet<String> = HashSet::new();
    // In identifier order, so which of two photos with one tag takes the
    // longer name never depends on how Photos lists them.
    let mut photos: Vec<&Photo> = photos.iter().collect();
    photos.sort_by(|a, b| a.id.cmp(&b.id));
    for photo in photos {
        let name = match name_of.get(&photo.id) {
            Some(name) => name.clone(),
            None => {
                let Some(mut name) = file_name(&photo.name, &tag(&photo.id)) else {
                    continue;
                };
                if index.contains_key(&name) {
                    match file_name(&photo.name, &hashed_tag(&photo.id)) {
                        Some(longer) => name = longer,
                        None => continue,
                    }
                }
                index.insert(name.clone(), photo.id.clone());
                name_of.insert(photo.id.clone(), name.clone());
                name
            }
        };
        changed |= place(&dir.join(&name), photo.taken)?;
        listed.insert(name);
    }
    // Before any file goes: a file with no entry would be out of reach.
    if index != before {
        write_index(dir, &index)?;
    }
    for name in index.keys().filter(|n| !listed.contains(*n)) {
        match std::fs::remove_file(dir.join(name)) {
            Ok(()) => changed = true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(in_dir(dir, &e)),
        }
    }
    Ok(changed)
}

/// A stub at `file` if nothing is there, with `taken` as its modified time:
/// the Grid sorts by it before the original is here. Returns whether it
/// made one.
fn place(file: &Path, taken: Option<SystemTime>) -> Result<bool, String> {
    let at = |e: std::io::Error| format!("{}: {e}", file.display());
    let taken = taken.unwrap_or(SystemTime::UNIX_EPOCH);
    match std::fs::symlink_metadata(file) {
        Ok(meta) => {
            if meta.is_file() && meta.modified().ok().map(unix_secs) != Some(unix_secs(taken)) {
                set_modified(file, taken).map_err(at)?;
            }
            Ok(false)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            crate::paths::write_atomic(file, &[], None).map_err(at)?;
            set_modified(file, taken).map_err(at)?;
            Ok(true)
        }
        Err(e) => Err(at(e)),
    }
}

/// Marks the original at `file` as used now. macOS doesn't on its own: it
/// updates the access time only of a file changed since it was last read.
pub(super) fn touch(file: &Path) {
    let now = std::fs::FileTimes::new().set_accessed(SystemTime::now());
    let _ = std::fs::File::open(file).and_then(|f| f.set_times(now));
}

fn set_modified(file: &Path, t: SystemTime) -> std::io::Result<()> {
    std::fs::File::options()
        .write(true)
        .open(file)?
        .set_modified(t)
}

/// Fills the stub at `file` with what `fetch` writes to the path it is
/// given. The stub stays as it was until the whole original is on disk.
pub(super) fn fill(
    file: &Path,
    fetch: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<(), String> {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let mut part = file.as_os_str().to_os_string();
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    part.push(format!(".{}-{n}.tmp", std::process::id()));
    let part = PathBuf::from(part);
    let filled = fetch(&part).and_then(|()| {
        let at = |e: std::io::Error| format!("{}: {e}", file.display());
        // A photo deleted meanwhile must not come back.
        let taken = std::fs::metadata(file)
            .and_then(|m| m.modified())
            .map_err(at)?;
        if std::fs::metadata(&part).map_err(at)?.len() == 0 {
            return Err("Apple Photos sent an empty file".into());
        }
        set_modified(&part, taken).map_err(at)?;
        std::fs::rename(&part, file).map_err(at)
    });
    if filled.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    filled
}

/// Turns the least recently used originals back into stubs until those left
/// take at most `max_bytes`, but none used within `in_use`. Returns how many
/// it turned.
pub(super) fn evict_to(root: &Path, max_bytes: u64, in_use: Duration) -> usize {
    let recent = SystemTime::now().checked_sub(in_use);
    let mut originals = Vec::new();
    let mut total = 0u64;
    for year in crate::navigation::list_subdirs(root) {
        for dir in crate::navigation::list_subdirs(&year)
            .into_iter()
            .chain([year])
        {
            if month_name(root, &dir).is_none() {
                continue;
            }
            let index = month_index(&dir);
            let Ok(files) = std::fs::read_dir(&dir) else {
                continue;
            };
            for file in files.flatten() {
                let name = file.file_name();
                let Some(name) = name.to_str() else { continue };
                if let Some(rest) = name.strip_suffix(".tmp") {
                    // A partial download a crash left, not one under way.
                    let old = file.metadata().and_then(|m| m.modified()).ok();
                    if index.contains_key(crate::paths::atomic_tmp_target(rest))
                        && old.zip(recent).is_some_and(|(m, r)| m <= r)
                    {
                        let _ = std::fs::remove_file(file.path());
                    }
                    continue;
                }
                // Only what Photos can send again.
                let Ok(meta) = file.metadata() else { continue };
                if meta.is_file() && meta.len() > 0 && index.contains_key(name) {
                    total = total.saturating_add(meta.len());
                    let used = meta.accessed().unwrap_or(SystemTime::UNIX_EPOCH);
                    originals.push((used, meta.len(), file.path(), meta.modified().ok()));
                }
            }
        }
    }
    originals.sort();
    let mut turned = 0;
    for (used, len, path, taken) in originals {
        if total <= max_bytes || recent.is_none_or(|r| used > r) {
            break;
        }
        let emptied = crate::paths::write_atomic(&path, &[], None)
            .and_then(|()| set_modified(&path, taken.unwrap_or(SystemTime::UNIX_EPOCH)));
        match emptied {
            Ok(()) => {
                total = total.saturating_sub(len);
                turned += 1;
            }
            Err(e) => eprintln!("[apple-photos] {}: {e}", path.display()),
        }
    }
    turned
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "A1B2C3D4-0000-0000-0000-000000000001/L0/001";
    const B: &str = "B1B2C3D4-0000-0000-0000-000000000002/L0/001";

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lp-mirror-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn at(secs: u64) -> Option<SystemTime> {
        Some(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
    }

    fn photo(id: &str, name: &str) -> Photo {
        Photo {
            id: id.into(),
            name: name.into(),
            taken: at(1_700_000_000),
        }
    }

    fn listed(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| !n.starts_with('.'))
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_new_photo_is_an_empty_file_dated_when_it_was_taken() {
        let dir = temp("stub");
        assert_eq!(sync_files(&dir, &[photo(A, "IMG_1.HEIC")]), Ok(true));
        let meta = std::fs::metadata(dir.join("IMG_1_A1B2C3D4.HEIC")).unwrap();
        assert_eq!(meta.len(), 0);
        assert_eq!(meta.modified().ok(), at(1_700_000_000));
        assert_eq!(sync_files(&dir, &[photo(A, "IMG_1.HEIC")]), Ok(false));
    }

    #[test]
    fn names_survive_a_lost_or_corrupt_index() {
        let dir = temp("names");
        let photos = [photo(A, "IMG_1.HEIC"), photo(B, "IMG_1.HEIC")];
        sync_files(&dir, &photos).unwrap();
        let names = listed(&dir);
        assert_eq!(names, ["IMG_1_A1B2C3D4.HEIC", "IMG_1_B1B2C3D4.HEIC"]);
        for broken in [None, Some("{not json")] {
            match broken {
                Some(text) => std::fs::write(dir.join(INDEX), text).unwrap(),
                None => std::fs::remove_file(dir.join(INDEX)).unwrap(),
            }
            // The other order, and only one of the two.
            sync_files(&dir, &photos[1..]).unwrap();
            assert_eq!(id_of(&dir.join(&names[1])).as_deref(), Some(B));
            sync_files(&dir, &photos).unwrap();
            assert_eq!(listed(&dir), names);
            assert_eq!(id_of(&dir.join(&names[0])).as_deref(), Some(A));
        }
    }

    #[test]
    fn a_photo_that_leaves_and_returns_keeps_its_name_and_sidecar() {
        let dir = temp("return");
        sync_files(&dir, &[photo(A, "a.jpg")]).unwrap();
        let sidecar = dir.join(".lightphotos").join("a_A1B2C3D4.jpg.xmp");
        std::fs::create_dir_all(dir.join(".lightphotos")).unwrap();
        std::fs::write(&sidecar, "{}").unwrap();
        assert_eq!(sync_files(&dir, &[]), Ok(true));
        assert!(listed(&dir).is_empty());
        assert!(sidecar.exists());
        assert_eq!(sync_files(&dir, &[photo(A, "a.jpg")]), Ok(true));
        assert_eq!(listed(&dir), ["a_A1B2C3D4.jpg"]);
    }

    #[test]
    fn an_index_that_names_files_elsewhere_is_not_followed() {
        let dir = temp("hostile");
        let month = dir.join("month");
        std::fs::create_dir_all(&month).unwrap();
        let outside = dir.join("victim.jpg");
        std::fs::write(&outside, "precious").unwrap();
        let absolute = outside.to_str().unwrap();
        let index = serde_json::json!({ "../victim.jpg": A, absolute: B, "..": A, "": A });
        std::fs::write(month.join(INDEX), index.to_string()).unwrap();
        sync_files(&month, &[]).unwrap();
        assert_eq!(std::fs::read(&outside).unwrap(), b"precious");
        assert!(month_index(&month).is_empty());

        std::fs::write(dir.join(INDEX), format!(r#"{{"{A}":"../../x"}}"#)).unwrap();
        let months = assign_months(&dir, &[(A.into(), at(1_700_000_000))]).unwrap();
        assert!(months.keys().all(|m| is_month_name(m)), "{months:?}");
    }

    #[test]
    fn a_file_the_index_does_not_know_is_left_alone() {
        let dir = temp("foreign");
        std::fs::write(dir.join("mine.jpg"), "x").unwrap();
        sync_files(&dir, &[]).unwrap();
        assert_eq!(listed(&dir), ["mine.jpg"]);
    }

    #[test]
    fn odd_names_from_photos_become_plain_ones() {
        assert_eq!(file_name("a/b:c.jpg", "T").as_deref(), Some("a-b-c_T.jpg"));
        assert_eq!(file_name("..jpg", "T").as_deref(), Some("Photo_T.jpg"));
        assert_eq!(
            file_name(".hidden.png", "T").as_deref(),
            Some("hidden_T.png")
        );
        assert_eq!(file_name("clip.mov", "T"), None);
        assert_eq!(file_name("", "T"), None);
        let long = file_name(&format!("{}.jpg", "写".repeat(300)), "T").unwrap();
        assert!(long.len() < 140 && is_photo_name(&long), "{long}");
    }

    #[test]
    fn a_failed_download_leaves_the_stub() {
        let dir = temp("fill");
        sync_files(&dir, &[photo(A, "a.jpg")]).unwrap();
        let file = dir.join("a_A1B2C3D4.jpg");
        let failed = fill(&file, |part| {
            std::fs::write(part, "half").unwrap();
            Err("offline".into())
        });
        assert_eq!(failed, Err("offline".to_string()));
        assert!(fill(&file, |part| std::fs::write(part, "")
            .map_err(|e| e.to_string()))
        .is_err());
        assert_eq!(std::fs::metadata(&file).unwrap().len(), 0);
        assert_eq!(listed(&dir), ["a_A1B2C3D4.jpg"]);

        fill(&file, |part| {
            std::fs::write(part, "whole").map_err(|e| e.to_string())
        })
        .unwrap();
        let meta = std::fs::metadata(&file).unwrap();
        assert_eq!((meta.len(), meta.modified().ok()), (5, at(1_700_000_000)));
    }

    #[test]
    fn a_photo_keeps_its_month_when_its_date_changes() {
        let root = temp("months");
        let id = A.to_string();
        // Mid-month, so no time zone moves it.
        let first = assign_months(&root, &[(id.clone(), at(1_700_000_000))]).unwrap();
        assert!(first.contains_key("2023/2023-11"), "{first:?}");
        sync_files(&root.join("2023/2023-11"), &[photo(A, "a.jpg")]).unwrap();
        let moved = [(id, at(1_600_000_000))];
        assert!(assign_months(&root, &moved)
            .unwrap()
            .contains_key("2023/2023-11"));
        std::fs::remove_file(root.join(INDEX)).unwrap();
        assert!(assign_months(&root, &moved)
            .unwrap()
            .contains_key("2023/2023-11"));
        assert_eq!(month_of(None), UNDATED);
    }

    #[test]
    fn eviction_empties_the_least_used_originals_photos_can_send_again() {
        let root = temp("evict");
        let dir = root.join("2023/2023-11");
        std::fs::create_dir_all(&dir).unwrap();
        sync_files(&dir, &[photo(A, "a.jpg"), photo(B, "b.jpg")]).unwrap();
        let (a, b) = (dir.join("a_A1B2C3D4.jpg"), dir.join("b_B1B2C3D4.jpg"));
        for (file, used) in [(&a, 1_750_000_000), (&b, 1_740_000_000)] {
            std::fs::write(file, "12345").unwrap();
            let times = std::fs::FileTimes::new()
                .set_accessed(at(used).unwrap())
                .set_modified(at(1_700_000_000).unwrap());
            std::fs::File::options()
                .write(true)
                .open(file)
                .unwrap()
                .set_times(times)
                .unwrap();
        }
        std::fs::write(dir.join("mine.jpg"), "1234567890").unwrap();
        std::fs::write(dir.join("a_A1B2C3D4.jpg.99-0.tmp"), "half").unwrap();

        assert_eq!(evict_to(&root, 5, Duration::ZERO), 1);
        let meta = std::fs::metadata(&b).unwrap();
        assert_eq!((meta.len(), meta.modified().ok()), (0, at(1_700_000_000)));
        assert_eq!(std::fs::metadata(&a).unwrap().len(), 5);
        assert!(dir.join("mine.jpg").exists());
        assert!(!dir.join("a_A1B2C3D4.jpg.99-0.tmp").exists());
    }

    #[test]
    fn eviction_spares_what_was_just_used() {
        let root = temp("evict-in-use");
        let dir = root.join("2024/2024-10");
        std::fs::create_dir_all(&dir).unwrap();
        const B: &str = "B1B2C3D4-0000-0000-0000-000000000002/L0/001";
        sync_files(&dir, &[photo(A, "a.jpg"), photo(B, "b.jpg")]).unwrap();
        let files: Vec<PathBuf> = month_index(&dir).into_keys().map(|n| dir.join(n)).collect();
        for file in &files {
            fill(file, |part| {
                std::fs::write(part, [1; 9]).map_err(|e| e.to_string())
            })
            .unwrap();
        }
        let hour_ago = SystemTime::now() - Duration::from_secs(3600);
        let times = std::fs::FileTimes::new().set_accessed(hour_ago);
        for file in &files {
            std::fs::File::open(file).unwrap().set_times(times).unwrap();
        }
        touch(&files[0]);
        let part = PathBuf::from(format!("{}.1-0.tmp", files[1].display()));
        std::fs::write(&part, [1]).unwrap();

        assert_eq!(evict_to(&root, 0, Duration::from_secs(60)), 1);
        let len = |f: &PathBuf| std::fs::metadata(f).unwrap().len();
        assert_eq!((len(&files[0]), len(&files[1])), (9, 0));
        assert!(part.exists(), "a download under way is left alone");
    }
}
