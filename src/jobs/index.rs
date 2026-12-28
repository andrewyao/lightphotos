// SPDX-License-Identifier: MIT OR Apache-2.0

//! "Index for Search" off the UI thread: one low-priority worker turns each
//! photo into its SigLIP2 vector. The model loads on the worker's first photo
//! and stays loaded while the pool lives, so the App drops the pool when a
//! run ends to give the memory back.
//!
//! One worker, not a quarter of the cores: the model runs on the GPU and
//! keeps it busy on its own.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::search::models::SIGLIP2;
use crate::search::store::{ConfigId, SearchStore, StoreError};
use crate::search::vector::{ImageEncoder, Rgba8, VectorError};
use crate::worker_pool::WorkerPool;

/// The decode size. The model sees 256 px, and a preview twice that leaves
/// room for its crop without decoding more than it needs.
const DECODE_PX: u32 = 512;

pub struct IndexRequest {
    pub path: PathBuf,
    /// The file's fingerprint before it was read, so a photo changed while
    /// it was indexed is stored as stale.
    pub key: i64,
}

pub struct IndexOutcome {
    pub path: PathBuf,
    pub key: i64,
    pub result: Result<Vec<f32>, IndexError>,
}

/// Why a photo has no vector.
#[derive(Debug)]
pub enum IndexError {
    /// The file can't be read as it is. Trying again needs a changed file.
    Photo(String),
    /// The photo isn't at hand just now, such as one Apple Photos can't send.
    Later(String),
    /// The model would not load or run, which says nothing of the photo.
    Model(String),
}

impl std::fmt::Display for IndexError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (IndexError::Photo(e) | IndexError::Later(e) | IndexError::Model(e)) = self;
        f.write_str(e)
    }
}

pub struct IndexPool {
    pool: WorkerPool<IndexRequest, Result<Vec<f32>, IndexError>>,
    outstanding: usize,
}

impl IndexPool {
    /// `None` when the worker could not start.
    pub fn new(model_dir: PathBuf) -> Option<Self> {
        let encoder: Mutex<Option<ImageEncoder>> = Mutex::new(None);
        let embed = move |req: &IndexRequest| -> Result<Vec<f32>, IndexError> {
            let mut slot = encoder
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if slot.is_none() {
                *slot = Some(ImageEncoder::load(&model_dir).map_err(model)?);
            }
            let Some(encoder) = slot.as_ref() else {
                return Err(IndexError::Model("the search model is not loaded".into()));
            };
            embed_photo(encoder, &req.path)
        };
        let run = move |req: &IndexRequest| Ok(embed(req));
        let pool = WorkerPool::spawn("index", 1, crate::jobs::score::lower_priority, run, |_| {
            "indexing panicked".into()
        });
        (pool.workers() > 0).then_some(Self {
            pool,
            outstanding: 0,
        })
    }

    /// How many more photos the worker takes: one to work on, and one so it
    /// isn't idle until the next poll.
    pub fn capacity(&self) -> usize {
        (self.pool.workers() * 2).saturating_sub(self.outstanding)
    }

    pub fn busy(&self) -> bool {
        self.outstanding > 0
    }

    pub fn submit(&mut self, req: IndexRequest) {
        if self.pool.submit(req) {
            self.outstanding += 1;
        }
    }

    pub fn poll(&mut self) -> Vec<IndexOutcome> {
        let out: Vec<IndexOutcome> = self
            .pool
            .poll()
            .into_iter()
            .map(|(req, result)| IndexOutcome {
                path: req.path,
                key: req.key,
                result: result.unwrap_or_else(|e| Err(IndexError::Model(e))),
            })
            .collect();
        self.outstanding = self.outstanding.saturating_sub(out.len());
        out
    }
}

/// The config the image vectors are stored under.
pub fn vector_config(store: &SearchStore) -> Result<ConfigId, StoreError> {
    store.config("vector", SIGLIP2.repo, SIGLIP2.revision)
}

/// The fingerprint the index keeps for `photo`. An Apple Photos stub and its
/// original share one, so downloading a photo doesn't index it again.
pub fn photo_key(photo: &Path) -> Option<i64> {
    crate::search::store::file_key(photo, |len| crate::apple_photos::cache_len(photo, len))
}

/// The photo as it came off the card, not as edited: an edit changes how a
/// photo looks, not what is in it.
fn embed_photo(encoder: &ImageEncoder, path: &Path) -> Result<Vec<f32>, IndexError> {
    // A photo that makes the decoder panic will do so again, while a panic in
    // the model says nothing of the photo.
    let decoded = std::panic::catch_unwind(|| preview(path))
        .unwrap_or_else(|_| Err("reading the photo panicked".into()));
    let img = decoded.map_err(|e| {
        if crate::apple_photos::is_stub(path) || !path.exists() {
            IndexError::Later(e)
        } else {
            IndexError::Photo(e)
        }
    })?;
    let pixels = crate::develop::image_ops::to_srgb8(&img);
    encoder
        .embed(&Rgba8 {
            width: img.width,
            height: img.height,
            pixels: &pixels,
        })
        .map_err(|e| match e {
            VectorError::BadImage | VectorError::BadOutput => IndexError::Photo(e.to_string()),
            _ => model(e),
        })
}

fn model(e: VectorError) -> IndexError {
    IndexError::Model(e.to_string())
}

/// Photos' own thumbnail of a photo whose original isn't here, so indexing a
/// library doesn't download it.
#[cfg(all(target_os = "macos", feature = "apple-photos"))]
fn preview(path: &Path) -> Result<crate::decode::image_decode::DecodedImage, String> {
    if crate::apple_photos::is_stub(path) {
        return crate::apple_photos::thumbnail(path, DECODE_PX);
    }
    decode_preview(path)
}

#[cfg(not(all(target_os = "macos", feature = "apple-photos")))]
fn preview(path: &Path) -> Result<crate::decode::image_decode::DecodedImage, String> {
    // Says why a stub can't be read in a build without Apple Photos.
    crate::apple_photos::ensure_local(path)?;
    decode_preview(path)
}

fn decode_preview(path: &Path) -> Result<crate::decode::image_decode::DecodedImage, String> {
    use crate::jobs::thumbnail::{decode_at_size, EmbeddedPreview};
    let img = decode_at_size(path, DECODE_PX, EmbeddedPreview::UseIfPresent)?;
    // A JPEG's EXIF thumbnail is too small to see what is in it.
    if img.width.min(img.height) < DECODE_PX / 4 {
        return decode_at_size(path, DECODE_PX, EmbeddedPreview::Never);
    }
    Ok(img)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `path` holding `bytes`, with a fixed modified time.
    fn write(path: &Path, bytes: &[u8]) {
        std::fs::write(path, bytes).unwrap();
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000))
            .unwrap();
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn an_apple_photos_stub_and_its_original_share_a_key() {
        let dir = crate::apple_photos::root().unwrap().join("index-key-test");
        std::fs::create_dir_all(&dir).unwrap();
        let photo = dir.join("a.jpg");
        write(&photo, b"");
        let stub = photo_key(&photo);
        write(&photo, b"the original");
        let original = photo_key(&photo);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(stub.is_some());
        assert_eq!(stub, original);
    }

    #[test]
    fn a_photo_elsewhere_that_changes_size_gets_a_new_key() {
        let photo = std::env::temp_dir().join(format!("lp-index-key-{}.jpg", std::process::id()));
        write(&photo, b"one");
        let before = photo_key(&photo);
        write(&photo, b"longer");
        let after = photo_key(&photo);
        std::fs::remove_file(&photo).unwrap();
        assert!(before.is_some());
        assert_ne!(before, after);
    }
}
