// SPDX-License-Identifier: MIT OR Apache-2.0

//! Indexing for search off the UI thread: one low-priority worker turns each
//! photo into its labels, on macOS, and its SigLIP2 vector, once the model is
//! here. The model loads on the first photo that wants a vector and stays
//! loaded while the pool lives, so the App drops the pool when a run ends to
//! give the memory back.
//!
//! One worker, not a quarter of the cores: the model runs on the GPU and
//! keeps it busy on its own.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::decode::image_decode::DecodedImage;
use crate::search::keyword::Label;
use crate::search::models::SIGLIP2;
use crate::search::store::{ConfigId, SearchStore, StoreError};
use crate::search::vector::{wide_decode_px, ImageEncoder, Rgba8, VectorError, VIEWS};
use crate::worker_pool::WorkerPool;

/// Whether this system can label photos, so that they are found by word with
/// no model downloaded.
pub const LABELS_OFFERED: bool = cfg!(target_os = "macos");

/// The decode size. The model sees 256 px, and a preview twice that keeps the
/// short side near it. A wide photo is decoded again, larger, for the model.
const DECODE_PX: u32 = 512;

/// What to work out for a photo.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Wants {
    pub labels: bool,
    pub vector: bool,
}

pub struct IndexRequest {
    pub path: PathBuf,
    /// The file's fingerprint before it was read, so a photo changed while
    /// it was indexed is stored as stale.
    pub key: i64,
    pub wants: Wants,
}

/// What came of a request: each part it asked for, and nothing for the rest.
#[derive(Default)]
pub struct Indexed {
    pub labels: Option<Result<Vec<Label>, IndexError>>,
    pub vector: Option<Result<Vec<f32>, IndexError>>,
}

impl Indexed {
    fn failed(wants: Wants, e: &IndexError) -> Self {
        Self {
            labels: wants.labels.then(|| Err(e.clone())),
            vector: wants.vector.then(|| Err(e.clone())),
        }
    }

    pub fn errors(&self) -> impl Iterator<Item = &IndexError> {
        let labels = self.labels.as_ref().and_then(|r| r.as_ref().err());
        let vector = self.vector.as_ref().and_then(|r| r.as_ref().err());
        labels.into_iter().chain(vector)
    }
}

pub struct IndexOutcome {
    pub path: PathBuf,
    pub key: i64,
    pub result: Indexed,
}

/// Why a photo has no labels or vector.
#[derive(Clone, Debug)]
pub enum IndexError {
    /// The file can't be read as it is. Trying again needs a changed file.
    Photo(String),
    /// The photo isn't at hand just now, such as one Apple Photos can't send.
    Later(String),
    /// The model, or macOS's own, would not load or run, which says nothing
    /// of the photo.
    Model(String),
}

impl std::fmt::Display for IndexError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (IndexError::Photo(e) | IndexError::Later(e) | IndexError::Model(e)) = self;
        f.write_str(e)
    }
}

pub struct IndexPool {
    pool: WorkerPool<IndexRequest, Indexed>,
    outstanding: usize,
}

impl IndexPool {
    /// `None` when the worker could not start.
    pub fn new(model_dir: PathBuf) -> Option<Self> {
        let encoder: Mutex<Option<ImageEncoder>> = Mutex::new(None);
        let run = move |req: &IndexRequest| -> Result<Indexed, String> {
            let photo = match read_photo(&req.path) {
                Ok(photo) => photo,
                Err(e) => return Ok(Indexed::failed(req.wants, &e)),
            };
            Ok(Indexed {
                labels: req.wants.labels.then(|| label_photo(&photo.view())),
                vector: req.wants.vector.then(|| {
                    let mut slot = encoder
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let encoder = match &mut *slot {
                        Some(encoder) => encoder,
                        None => slot.insert(ImageEncoder::load(&model_dir).map_err(model)?),
                    };
                    let wide = read_wide(&req.path, &photo);
                    embed_photo(encoder, &wide.as_ref().unwrap_or(&photo).view())
                }),
            })
        };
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
                result: result
                    .unwrap_or_else(|e| Indexed::failed(req.wants, &IndexError::Model(e))),
            })
            .collect();
        self.outstanding = self.outstanding.saturating_sub(out.len());
        out
    }
}

/// The configs this computer fills the index under: what it can work out for
/// a photo now.
#[derive(Clone, Copy, Debug, Default)]
pub struct Configs {
    pub labels: Option<ConfigId>,
    pub vector: Option<ConfigId>,
}

impl Configs {
    /// `model` is whether the search model is downloaded.
    pub fn open(store: &SearchStore, model: bool) -> Result<Self, StoreError> {
        let params = format!("{}, {VIEWS}", SIGLIP2.revision);
        let vector = model.then(|| store.config("vector", SIGLIP2.repo, &params));
        Ok(Self {
            labels: labels_config(store)?,
            vector: vector.transpose()?,
        })
    }

    pub fn all(&self) -> Vec<ConfigId> {
        self.labels.into_iter().chain(self.vector).collect()
    }

    /// What `photo` lacks as its file is now.
    pub fn wants(&self, store: &SearchStore, photo: &Path) -> Result<Wants, StoreError> {
        let photo = [photo.to_path_buf()];
        let lacks = |config: Option<ConfigId>| match config {
            Some(config) => Ok(!store.stale(&photo, &[config], photo_key)?.is_empty()),
            None => Ok::<_, StoreError>(false),
        };
        Ok(Wants {
            labels: lacks(self.labels)?,
            vector: lacks(self.vector)?,
        })
    }
}

#[cfg(target_os = "macos")]
fn labels_config(store: &SearchStore) -> Result<Option<ConfigId>, StoreError> {
    use crate::search::labels::{revision, MODEL};
    // The size counts: a smaller picture gets other labels.
    let params = format!("revision {}, {DECODE_PX} px", revision());
    store.config("labels", MODEL, &params).map(Some)
}

#[cfg(not(target_os = "macos"))]
fn labels_config(_: &SearchStore) -> Result<Option<ConfigId>, StoreError> {
    Ok(None)
}

/// The fingerprint the index keeps for `photo`. An Apple Photos stub and its
/// original share one, so downloading a photo doesn't index it again.
pub fn photo_key(photo: &Path) -> Option<i64> {
    crate::search::store::file_key(photo, |len| crate::apple_photos::cache_len(photo, len))
}

struct Photo {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

impl Photo {
    fn view(&self) -> Rgba8<'_> {
        Rgba8 {
            width: self.width,
            height: self.height,
            pixels: &self.pixels,
        }
    }
}

/// The photo as it came off the card, not as edited: an edit changes how a
/// photo looks, not what is in it.
fn read_photo(path: &Path) -> Result<Photo, IndexError> {
    // A photo that makes the decoder panic will do so again, while a panic in
    // the model says nothing of the photo.
    let decoded = std::panic::catch_unwind(|| preview(path, DECODE_PX))
        .unwrap_or_else(|_| Err("reading the photo panicked".into()));
    let img = decoded.map_err(|e| {
        if crate::apple_photos::is_stub(path) || !path.exists() {
            IndexError::Later(e)
        } else {
            IndexError::Photo(e)
        }
    })?;
    if img.width == 0 || img.height == 0 {
        return Err(IndexError::Photo("the photo is empty".into()));
    }
    Ok(photo_of(&img))
}

fn photo_of(img: &DecodedImage) -> Photo {
    Photo {
        width: img.width,
        height: img.height,
        pixels: crate::develop::image_ops::to_srgb8(img).into(),
    }
}

/// A wide photo with enough pixels for each square the model sees. `None`
/// when `small`, its first decode, will do, or no better one can be had.
fn read_wide(path: &Path, small: &Photo) -> Option<Photo> {
    let px = wide_decode_px(small.width, small.height)?;
    // One under the size asked for already has every pixel of the file.
    if small.width.max(small.height) < DECODE_PX {
        return None;
    }
    let img = std::panic::catch_unwind(|| preview(path, px)).ok()?.ok()?;
    (img.width.max(img.height) > small.width.max(small.height)).then(|| photo_of(&img))
}

fn embed_photo(encoder: &ImageEncoder, photo: &Rgba8) -> Result<Vec<f32>, IndexError> {
    encoder.embed(photo).map_err(|e| match e {
        VectorError::BadImage | VectorError::BadOutput => IndexError::Photo(e.to_string()),
        _ => model(e),
    })
}

#[cfg(target_os = "macos")]
fn label_photo(photo: &Rgba8) -> Result<Vec<Label>, IndexError> {
    crate::search::labels::classify(photo).map_err(IndexError::Model)
}

#[cfg(not(target_os = "macos"))]
fn label_photo(_: &Rgba8) -> Result<Vec<Label>, IndexError> {
    Err(IndexError::Model("only macOS labels photos".into()))
}

fn model(e: VectorError) -> IndexError {
    IndexError::Model(e.to_string())
}

/// Photos' own thumbnail of a photo whose original isn't here, so indexing a
/// library doesn't download it.
#[cfg(all(target_os = "macos", feature = "apple-photos"))]
fn preview(path: &Path, px: u32) -> Result<DecodedImage, String> {
    if crate::apple_photos::is_stub(path) {
        return crate::apple_photos::thumbnail(path, px);
    }
    decode_preview(path, px)
}

#[cfg(not(all(target_os = "macos", feature = "apple-photos")))]
fn preview(path: &Path, px: u32) -> Result<DecodedImage, String> {
    // Says why a stub can't be read in a build without Apple Photos.
    crate::apple_photos::ensure_local(path)?;
    decode_preview(path, px)
}

fn decode_preview(path: &Path, px: u32) -> Result<DecodedImage, String> {
    use crate::jobs::thumbnail::{decode_at_size, EmbeddedPreview};
    let img = decode_at_size(path, px, EmbeddedPreview::UseIfPresent)?;
    // A JPEG's EXIF thumbnail is too small to see what is in it.
    if img.width.min(img.height) < DECODE_PX / 4 || img.width.max(img.height) < px / 2 {
        return decode_at_size(path, px, EmbeddedPreview::Never);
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
