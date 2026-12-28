// SPDX-License-Identifier: MIT OR Apache-2.0

//! A stand-in for `kit` in tests: a library in memory, so no test asks for
//! permission or reads the developer's photos.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::SystemTime;

use crate::decode::image_decode::{DecodedImage, DecodedImageFields, PixelFormat};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Access {
    Granted,
    Denied,
    Restricted,
    NoBundle,
}

#[derive(Clone)]
pub(crate) struct FakePhoto {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) taken: SystemTime,
}

pub(crate) struct Library {
    pub(crate) access: Access,
    pub(crate) photos: Vec<FakePhoto>,
    /// What a download writes, or why it fails.
    pub(crate) original: Result<Vec<u8>, String>,
    pub(crate) downloads: Vec<String>,
    pub(crate) allow_delete: bool,
    /// How many photos have edits made in Photos.
    pub(crate) edited: usize,
    /// Every edit sent: identifier, whether it had a JPEG, and favorite.
    pub(crate) sent: Vec<(String, bool, bool)>,
}

static LIBRARY: Mutex<Library> = Mutex::new(Library {
    access: Access::Granted,
    photos: Vec::new(),
    original: Ok(Vec::new()),
    downloads: Vec::new(),
    allow_delete: true,
    edited: 0,
    sent: Vec::new(),
});

pub(crate) fn library() -> MutexGuard<'static, Library> {
    LIBRARY.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Holds the one library and mirror for a test, both starting with only
/// `photos`: `(identifier, file name, days since 1970)`.
pub(crate) fn only(photos: &[(&str, &str, u64)]) -> MutexGuard<'static, ()> {
    static ONE_TEST: Mutex<()> = Mutex::new(());
    let turn = ONE_TEST.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(root) = super::root() {
        let _ = std::fs::remove_dir_all(root);
    }
    let photos = photos.iter().map(|&(id, name, day)| FakePhoto {
        id: id.into(),
        name: name.into(),
        taken: SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(day * 86_400 + 43_200),
    });
    *library() = Library {
        access: Access::Granted,
        photos: photos.collect(),
        original: Ok(include_bytes!("../../assets/samples/pine.jpg").to_vec()),
        downloads: Vec::new(),
        allow_delete: true,
        edited: 0,
        sent: Vec::new(),
    };
    turn
}

pub(crate) fn access() -> Access {
    library().access
}

pub(crate) fn ask_access() -> Access {
    access()
}

pub(crate) fn list() -> Result<Vec<(String, Option<SystemTime>)>, String> {
    let lib = library();
    Ok(lib
        .photos
        .iter()
        .map(|p| (p.id.clone(), Some(p.taken)))
        .collect())
}

pub(crate) fn file_names(ids: &[String]) -> Result<Vec<(String, String)>, String> {
    let lib = library();
    let named = lib.photos.iter().filter(|p| ids.contains(&p.id));
    Ok(named.map(|p| (p.id.clone(), p.name.clone())).collect())
}

pub(crate) fn thumbnail(_id: &str, _max_px: u32) -> Result<DecodedImage, String> {
    Ok(DecodedImage::new_tracked(DecodedImageFields {
        width: 2,
        height: 1,
        rgba: vec![9, 9, 9, 255, 9, 9, 9, 255],
        pixel_format: PixelFormat::Srgb8,
    }))
}

pub(crate) fn download(id: &str, to: &Path) -> Result<(), String> {
    let bytes = {
        let mut lib = library();
        lib.downloads.push(id.to_string());
        lib.original.clone()?
    };
    std::fs::write(to, bytes).map_err(|e| e.to_string())
}

pub(crate) fn delete(ids: &[String]) -> Result<bool, String> {
    let mut lib = library();
    if !lib.allow_delete {
        return Ok(false);
    }
    lib.photos.retain(|p| !ids.contains(&p.id));
    Ok(true)
}

pub(crate) struct Edit {
    pub(crate) id: String,
    pub(crate) version: Option<PathBuf>,
    pub(crate) favorite: bool,
}

pub(crate) fn count_edited(_ids: &[String]) -> Result<usize, String> {
    Ok(library().edited)
}

pub(crate) fn send(edits: &[Edit]) -> Result<(), String> {
    for edit in edits {
        let jpeg = match &edit.version {
            Some(path) => std::fs::read(path)
                .map_err(|e| e.to_string())?
                .starts_with(&[0xff, 0xd8]),
            None => false,
        };
        library().sent.push((edit.id.clone(), jpeg, edit.favorite));
    }
    Ok(())
}
