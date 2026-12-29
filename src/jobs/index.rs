// SPDX-License-Identifier: MIT OR Apache-2.0

//! Indexing for search off the UI thread: two low-priority workers turn
//! each photo into its labels, on macOS, and its SigLIP2 vector, once the
//! model is here, and save both. The model loads on the first photo that
//! wants a vector and stays loaded while the pool lives, so the App drops the
//! pool when a run ends to give the memory back.
//!
//! The workers read and label photos side by side and take turns with the
//! one model: it runs on the GPU and keeps it busy on its own, and a second
//! copy would only take memory.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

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

/// With two the model always has a photo waiting. A third gained 2% on an M4
/// Pro.
const MAX_WORKERS: usize = 2;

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
    /// Where to save the result, and under what.
    pub catalog_dir: PathBuf,
    pub configs: Configs,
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

/// What the workers share.
struct Indexer {
    model_dir: PathBuf,
    encoder: Mutex<Option<ImageEncoder>>,
    /// The index saved to last, and its catalog.
    store: Mutex<Option<(PathBuf, SearchStore)>>,
}

impl Indexer {
    fn index(&self, req: &IndexRequest) -> Indexed {
        let result = match read_photo(&req.path) {
            Ok(photo) => Indexed {
                labels: req.wants.labels.then(|| label_photo(&photo.view())),
                vector: req.wants.vector.then(|| self.embed(&req.path, &photo)),
            },
            Err(e) => Indexed::failed(req.wants, &e),
        };
        if let Err(e) = self.save(req, &result) {
            eprintln!("[search] {}: {e}", req.path.display());
        }
        result
    }

    fn embed(&self, path: &Path, photo: &Photo) -> Result<Vec<f32>, IndexError> {
        let wide = read_wide(path, photo);
        let mut slot = self.encoder.lock().unwrap_or_else(PoisonError::into_inner);
        let encoder = match &mut *slot {
            Some(encoder) => encoder,
            None => slot.insert(ImageEncoder::load(&self.model_dir).map_err(model)?),
        };
        embed_photo(encoder, &wide.as_ref().unwrap_or(photo).view())
    }

    /// Save to the catalog the photo was queued for, whichever is open now.
    fn save(&self, req: &IndexRequest, result: &Indexed) -> Result<(), StoreError> {
        let mut slot = self.store.lock().unwrap_or_else(PoisonError::into_inner);
        let open = slot.take().filter(|(dir, _)| *dir == req.catalog_dir);
        let (_, store) = slot.insert(match open {
            Some(open) => open,
            None => (
                req.catalog_dir.clone(),
                SearchStore::open(&req.catalog_dir)?,
            ),
        });
        if let (Some(result), Some(config)) = (&result.labels, req.configs.labels) {
            match result {
                Ok(labels) => store.put_labels(&req.path, req.key, config, labels),
                Err(e) => put_failure(store, req, config, e),
            }?;
        }
        if let (Some(result), Some(config)) = (&result.vector, req.configs.vector) {
            match result {
                Ok(vec) => store.put_vector(&req.path, req.key, config, vec),
                Err(e) => put_failure(store, req, config, e),
            }?;
        }
        Ok(())
    }
}

/// Note a photo that can't be read, unless its file changed or went away
/// while it was: that says nothing of the file as it is now.
fn put_failure(
    store: &mut SearchStore,
    req: &IndexRequest,
    config: ConfigId,
    e: &IndexError,
) -> Result<(), StoreError> {
    if matches!(e, IndexError::Photo(_)) && photo_key(&req.path) == Some(req.key) {
        return store.put_failure(&req.path, req.key, config);
    }
    Ok(())
}

pub struct IndexPool {
    pool: WorkerPool<IndexRequest, Indexed>,
    outstanding: usize,
}

impl IndexPool {
    /// `None` when no worker could start.
    pub fn new(model_dir: PathBuf) -> Option<Self> {
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        let workers = (cores / 4).clamp(1, MAX_WORKERS);
        let indexer = Indexer {
            model_dir,
            encoder: Mutex::new(None),
            store: Mutex::new(None),
        };
        let run = move |req: &IndexRequest| Ok(indexer.index(req));
        let pool = WorkerPool::spawn(
            "index",
            workers,
            crate::jobs::score::lower_priority,
            run,
            |_| "indexing panicked".into(),
        );
        (pool.workers() > 0).then_some(Self {
            pool,
            outstanding: 0,
        })
    }

    /// How many more photos the workers take: one each to work on, and one so
    /// none is idle until the next poll.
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

    fn request(path: &Path, catalog: &Path, configs: Configs) -> IndexRequest {
        IndexRequest {
            path: path.into(),
            key: photo_key(path).unwrap(),
            wants: Wants {
                labels: false,
                vector: true,
            },
            catalog_dir: catalog.into(),
            configs,
        }
    }

    #[test]
    fn a_result_goes_to_the_catalog_its_photo_was_queued_for() {
        use crate::app::test_support::temp_folder;
        let photo = temp_folder("index-save").join("a.jpg");
        write(&photo, b"one");
        let catalogs = [temp_folder("index-save-1"), temp_folder("index-save-2")];
        let indexer = Indexer {
            model_dir: PathBuf::new(),
            encoder: Mutex::new(None),
            store: Mutex::new(None),
        };
        let vector = |x: f32| Indexed {
            labels: None,
            vector: Some(Ok(vec![x])),
        };
        let configs = catalogs
            .each_ref()
            .map(|c| Configs::open(&SearchStore::open(c).unwrap(), true).unwrap());
        // The second's photo lands between two of the first's.
        for (at, x) in [(0, 1.0), (1, 2.0), (0, 3.0)] {
            let req = request(&photo, &catalogs[at], configs[at]);
            indexer.save(&req, &vector(x)).unwrap();
        }
        for (at, x) in [(0, 3.0), (1, 2.0)] {
            let store = SearchStore::open(&catalogs[at]).unwrap();
            let config = configs[at].vector.unwrap();
            let (found, _) = store
                .vectors(std::slice::from_ref(&photo), config, 1, photo_key)
                .unwrap();
            assert_eq!(found, [(photo.clone(), vec![x])]);
        }
    }

    #[test]
    fn several_workers_note_the_bad_photo_and_answer_for_each() {
        use crate::app::test_support::temp_folder;
        let (dir, catalog) = (temp_folder("index-bad"), temp_folder("index-bad-catalog"));
        let photos: Vec<PathBuf> = (0..5).map(|n| dir.join(format!("{n}.jpg"))).collect();
        let px = [20, 90, 200, 255].repeat(64 * 48);
        for p in &photos {
            let quality = crate::decode::image_encode::JpegQuality::Export;
            crate::decode::image_encode::encode_jpeg(p, 64, 48, &px, quality).unwrap();
        }
        write(&photos[2], b"not a photo");
        let store = SearchStore::open(&catalog).unwrap();
        let configs = Configs::open(&store, true).unwrap();
        // No model there, which is no fault of the photos.
        let mut pool = IndexPool::new(catalog.join("no-model")).unwrap();
        for p in &photos {
            pool.submit(request(p, &catalog, configs));
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let mut got = Vec::new();
        while pool.busy() {
            assert!(std::time::Instant::now() < deadline, "stalled");
            got.extend(pool.poll());
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(got.len(), 5);
        let config = [configs.vector.unwrap()];
        let untried = store.untried(&photos, &config, photo_key).unwrap();
        assert_eq!(untried.len(), 4, "only the bad one is passed by");
        assert!(!untried.contains(&photos[2]));
    }
}
