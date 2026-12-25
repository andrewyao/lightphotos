// SPDX-License-Identifier: MIT OR Apache-2.0

//! The kept security-scoped bookmarks, one per picked path, in one `prefs`
//! file. Access taken from one lasts until the app quits: photo folders are
//! read from many threads, so no point before that is safe to end it.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use objc2::runtime::Bool;
use objc2_foundation::{
    NSData, NSString, NSURLBookmarkCreationOptions, NSURLBookmarkResolutionOptions, NSURL,
};
use serde::{Deserialize, Serialize};

const PREF: &str = "folder_access";
/// The oldest go first past this. One catalog lists at most 1000 folders.
const MAX_GRANTS: usize = 2000;
/// A bookmark is under 2 KB in practice.
const MAX_BOOKMARK_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Grant {
    path: PathBuf,
    /// Hex, since JSON has no bytes.
    bookmark: String,
    /// This launch has the access.
    #[serde(skip)]
    active: bool,
}

/// Newest last.
static GRANTS: Mutex<Vec<Grant>> = Mutex::new(Vec::new());

fn grants() -> std::sync::MutexGuard<'static, Vec<Grant>> {
    GRANTS.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) fn remember(path: &Path) {
    match bookmark(path) {
        Ok(bytes) => {
            let mut kept = grants();
            keep(&mut kept, path, &bytes);
            save(&kept);
        }
        Err(e) => eprintln!("[access] can't keep access to {}: {e}", path.display()),
    }
}

pub(super) fn restore_all() {
    let mut kept = match crate::persist::prefs::load_checked(PREF) {
        Ok(Some(json)) => parse(&json).unwrap_or_else(|e| {
            eprintln!("[access] the kept folder access can't be read: {e}");
            Vec::new()
        }),
        Ok(None) => return,
        Err(e) => {
            eprintln!("[access] {e}");
            return;
        }
    };
    let mut renewed = false;
    for grant in &mut kept {
        renewed |= activate(grant);
    }
    if renewed {
        save(&kept);
    }
    *grants() = kept;
}

pub(super) fn regain(dir: &Path) {
    let mut kept = grants();
    let mut renewed = false;
    for grant in kept.iter_mut() {
        if !grant.active && dir.starts_with(&grant.path) {
            renewed |= activate(grant);
        }
    }
    if renewed {
        save(&kept);
    }
}

fn keep(kept: &mut Vec<Grant>, path: &Path, bookmark: &[u8]) {
    kept.retain(|g| g.path != path);
    kept.push(Grant {
        path: path.to_path_buf(),
        bookmark: to_hex(bookmark),
        active: true,
    });
    let over = kept.len().saturating_sub(MAX_GRANTS);
    kept.drain(..over);
}

fn parse(json: &str) -> Result<Vec<Grant>, String> {
    let mut kept: Vec<Grant> = serde_json::from_str(json).map_err(|e| e.to_string())?;
    let over = kept.len().saturating_sub(MAX_GRANTS);
    kept.drain(..over);
    Ok(kept)
}

fn save(kept: &[Grant]) {
    let saved = serde_json::to_string(kept)
        .map_err(|e| e.to_string())
        .and_then(|json| crate::persist::prefs::save(PREF, &json));
    if let Err(e) = saved {
        eprintln!("[access] can't save the kept folder access: {e}");
    }
}

fn to_hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut hex, b| {
        let _ = write!(hex, "{b:02x}");
        hex
    })
}

fn from_hex(hex: &str) -> Option<Vec<u8>> {
    if hex.is_empty() || !hex.len().is_multiple_of(2) || hex.len() / 2 > MAX_BOOKMARK_BYTES {
        return None;
    }
    let digit = |b: u8| char::from(b).to_digit(16);
    let (pairs, _) = hex.as_bytes().as_chunks::<2>();
    pairs
        .iter()
        .map(|&[hi, lo]| u8::try_from(digit(hi)? * 16 + digit(lo)?).ok())
        .collect()
}

/// Take `grant`'s access for this launch. A folder that isn't there now, or
/// has moved, keeps its grant and stays inactive. Returns whether the
/// bookmark was out of date and replaced.
fn activate(grant: &mut Grant) -> bool {
    let Some(bytes) = from_hex(&grant.bookmark) else {
        eprintln!("[access] {}: malformed bookmark", grant.path.display());
        return false;
    };
    let mut stale = Bool::NO;
    let options = NSURLBookmarkResolutionOptions::WithSecurityScope
        | NSURLBookmarkResolutionOptions::WithoutUI
        | NSURLBookmarkResolutionOptions::WithoutMounting;
    // SAFETY: `stale` is a live local the call writes before it returns.
    let resolved = unsafe {
        NSURL::URLByResolvingBookmarkData_options_relativeToURL_bookmarkDataIsStale_error(
            &NSData::with_bytes(&bytes),
            options,
            None,
            &mut stale,
        )
    };
    let url = match resolved {
        Ok(url) => url,
        Err(e) => {
            let why = e.localizedDescription();
            eprintln!("[access] {}: {why}", grant.path.display());
            return false;
        }
    };
    let there = url.path().map(|p| PathBuf::from(p.to_string()));
    if !there.is_some_and(|there| same_folder(&there, &grant.path)) {
        eprintln!("[access] {} has moved", grant.path.display());
        return false;
    }
    // SAFETY: `url` came from a security-scoped bookmark. Nothing calls the
    // matching stop, so the access is never ended while a thread uses it.
    grant.active = unsafe { url.startAccessingSecurityScopedResource() };
    if !grant.active {
        eprintln!(
            "[access] {}: macOS refused the kept access",
            grant.path.display()
        );
        return false;
    }
    if !stale.as_bool() {
        return false;
    }
    match bookmark(&grant.path) {
        Ok(fresh) => {
            grant.bookmark = to_hex(&fresh);
            true
        }
        Err(_) => false,
    }
}

/// The bookmark resolves to the folder's real path, while the pick may have
/// gone through a link.
fn same_folder(resolved: &Path, picked: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let id = |p: &Path| std::fs::metadata(p).ok().map(|m| (m.dev(), m.ino()));
    resolved == picked || id(resolved).is_some_and(|there| id(picked) == Some(there))
}

fn bookmark(path: &Path) -> Result<Vec<u8>, String> {
    let text = path.to_str().ok_or("the path is not valid UTF-8")?;
    let url = NSURL::fileURLWithPath(&NSString::from_str(text));
    url.bookmarkDataWithOptions_includingResourceValuesForKeys_relativeToURL_error(
        NSURLBookmarkCreationOptions::WithSecurityScope,
        None,
        None,
    )
    .map(|data| data.to_vec())
    .map_err(|e| e.localizedDescription().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grant(path: &str, bookmark: &str) -> Grant {
        Grant {
            path: PathBuf::from(path),
            bookmark: bookmark.into(),
            active: false,
        }
    }

    #[test]
    fn a_kept_grant_survives_the_file_and_starts_inactive() {
        let mut kept = Vec::new();
        keep(&mut kept, Path::new("/photos"), &[0, 0x7f, 0xff]);
        let back = parse(&serde_json::to_string(&kept).unwrap()).unwrap();
        assert_eq!(back, [grant("/photos", "007fff")]);
        assert_eq!(from_hex(&back[0].bookmark), Some(vec![0, 0x7f, 0xff]));
    }

    #[test]
    fn picking_a_folder_again_replaces_its_grant() {
        let mut kept = vec![grant("/a", "00"), grant("/b", "01")];
        keep(&mut kept, Path::new("/a"), &[2]);
        let order: Vec<_> = kept.iter().map(|g| (&*g.path, &*g.bookmark)).collect();
        assert_eq!(order, [(Path::new("/b"), "01"), (Path::new("/a"), "02")]);
    }

    #[test]
    fn the_oldest_grants_go_past_the_cap() {
        let mut kept = Vec::new();
        for i in 0..MAX_GRANTS + 3 {
            keep(&mut kept, &PathBuf::from(format!("/{i}")), &[1]);
        }
        assert_eq!(kept.len(), MAX_GRANTS);
        assert_eq!(kept[0].path, Path::new("/3"));
    }

    #[test]
    fn malformed_and_truncated_files_are_errors_not_panics() {
        for json in [
            "",
            "{",
            "[{\"path\":\"/a\"",
            "{\"path\":1}",
            "[{\"path\":\"/a\"}]",
        ] {
            assert!(parse(json).is_err(), "{json:?}");
        }
    }

    #[test]
    fn a_bad_bookmark_never_activates() {
        let long = "00".repeat(MAX_BOOKMARK_BYTES + 1);
        for hex in ["", "0", "zz", "é0", "00ff", &long] {
            let mut bad = grant("/photos", hex);
            assert!(!activate(&mut bad), "nothing to renew");
            assert!(!bad.active);
        }
    }

    #[test]
    fn a_folder_that_is_gone_keeps_its_grant() {
        let dir = std::env::temp_dir().join(format!("lp-access-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut kept = Vec::new();
        // Outside the sandbox a scoped bookmark can't always be made; a
        // plain failure to resolve is the same path from here on.
        keep(&mut kept, &dir, &bookmark(&dir).unwrap_or_else(|_| vec![1]));
        kept[0].active = false;
        std::fs::remove_dir_all(&dir).unwrap();
        activate(&mut kept[0]);
        assert!(!kept[0].active);
        assert_eq!(kept.len(), 1);
    }
}
