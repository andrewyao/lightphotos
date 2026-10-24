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

use crate::search::vector::{ImageEncoder, Rgba8};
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
    pub result: Result<Vec<f32>, String>,
}

pub struct IndexPool {
    pool: WorkerPool<IndexRequest, Vec<f32>>,
    outstanding: usize,
}

impl IndexPool {
    /// `None` when the worker could not start.
    pub fn new(model_dir: PathBuf) -> Option<Self> {
        let encoder: Mutex<Option<ImageEncoder>> = Mutex::new(None);
        let run = move |req: &IndexRequest| -> Result<Vec<f32>, String> {
            let mut slot = encoder
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if slot.is_none() {
                *slot = Some(ImageEncoder::load(&model_dir).map_err(|e| e.to_string())?);
            }
            let Some(encoder) = slot.as_ref() else {
                return Err("the search model is not loaded".into());
            };
            embed_photo(encoder, &req.path)
        };
        let pool = WorkerPool::spawn("index", 1, crate::jobs::score::lower_priority, run, |_| {
            "indexing panicked".into()
        });
        (pool.workers() > 0).then_some(Self {
            pool,
            outstanding: 0,
        })
    }

    /// How many more photos the worker can start right now.
    pub fn capacity(&self) -> usize {
        self.pool.workers().saturating_sub(self.outstanding)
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
                result,
            })
            .collect();
        self.outstanding = self.outstanding.saturating_sub(out.len());
        out
    }
}

/// The photo as it came off the card, not as edited: an edit changes how a
/// photo looks, not what is in it.
fn embed_photo(encoder: &ImageEncoder, path: &Path) -> Result<Vec<f32>, String> {
    use crate::jobs::thumbnail::{decode_at_size, EmbeddedPreview};
    let mut img = decode_at_size(path, DECODE_PX, EmbeddedPreview::UseIfPresent)?;
    // A JPEG's EXIF thumbnail is too small to see what is in it.
    if img.width.min(img.height) < DECODE_PX / 4 {
        img = decode_at_size(path, DECODE_PX, EmbeddedPreview::Never)?;
    }
    let pixels = crate::develop::image_ops::to_srgb8(&img);
    encoder
        .embed(&Rgba8 {
            width: img.width,
            height: img.height,
            pixels: &pixels,
        })
        .map_err(|e| e.to_string())
}
