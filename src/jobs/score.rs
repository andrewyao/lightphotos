// SPDX-License-Identifier: MIT OR Apache-2.0

//! Scoring photos on request. The user picks the photos; nothing here sweeps
//! a folder. Each photo is decoded at a small preview size, has its edits
//! baked in so the score describes what the user sees, and is measured.
//!
//! The work runs on its own few low-priority workers, apart from the decode
//! pool, so a scoring job never queues ahead of the thumbnails on screen.
//! [`PhotoJob`](super::photo_job::PhotoJob) hands the pool one photo per free worker and no more, so the
//! queue never holds more than the workers can start.

use std::path::{Path, PathBuf};
use std::thread;

use crate::develop::fill::FillInput;
use crate::develop::{Adjustments, MaskInput, TouchUp};
use crate::scoring::quality::QualityScore;
use crate::worker_pool::WorkerPool;

/// Everything one worker needs to score one photo, owned so it never reads
/// app state.
pub struct ScoreRequest {
    pub path: PathBuf,
    pub adj: Adjustments,
    pub touchups: Vec<TouchUp>,
    pub masks: MaskInput,
    pub fills: FillInput,
    pub rot: u8,
    /// The edit signature of `adj`, `touchups` and `rot`, stored with the
    /// score so a later edit marks it stale.
    pub edits: u64,
}

pub struct ScoreOutcome {
    pub path: PathBuf,
    pub edits: u64,
    pub result: Result<QualityScore, String>,
}

/// Decode a preview, bake the edits in, and score the result.
#[hotpath::measure]
pub fn score_photo(req: &ScoreRequest) -> Result<QualityScore, String> {
    crate::apple_photos::ensure_local(&req.path)?;
    let img = preview(&req.path)?;
    // Grain and Vignette are looks, not faults: grain would score as noise.
    // Sharpening would score as focus the camera never had.
    let adj = crate::develop::Adjustments {
        vignette: Default::default(),
        grain: Default::default(),
        sharpening: Default::default(),
        ..req.adj
    };
    let masks = req
        .masks
        .clone()
        .resolve(&req.path)
        .map_err(|e| e.to_string())?;
    let fills = req
        .fills
        .clone()
        .resolve(&req.path)
        .map_err(|e| e.to_string())?;
    let (w, h, rgba) = crate::develop::image_ops::bake_edited(
        &img,
        &adj,
        crate::develop::image_ops::Retouch {
            fills: &fills,
            touchups: &req.touchups,
        },
        &masks,
        req.rot,
    );
    if w == 0 || h == 0 {
        return Err("the edited preview is empty".into());
    }
    Ok(crate::scoring::judge::judge(&rgba, w, h))
}

/// A preview at the analysis size. The embedded preview is the fast path,
/// but a JPEG's EXIF thumbnail is far too small to judge focus on, so a short
/// result is decoded again from the image itself.
fn preview(path: &Path) -> Result<crate::decode::image_decode::DecodedImage, String> {
    use crate::jobs::thumbnail::{decode_at_size, EmbeddedPreview};
    let px = crate::scoring::quality::ANALYSIS_PX;
    let img = decode_at_size(path, px, EmbeddedPreview::UseIfPresent)?;
    if img.width.max(img.height) >= px {
        return Ok(img);
    }
    decode_at_size(path, px, EmbeddedPreview::Never)
}

/// The scoring workers. Two to four of them, a quarter of the cores, so a
/// job leaves the rest of the machine to the decode pool and the UI.
pub struct ScorePool {
    pool: WorkerPool<ScoreRequest, QualityScore>,
    /// Submitted and not yet polled back.
    outstanding: usize,
}

impl ScorePool {
    /// `None` off macOS, where Vision's face and aesthetics signals are
    /// missing and a technical-only score would mislead, and when no worker
    /// could start. A pool with no workers would hold a job open forever.
    pub fn new() -> Option<Self> {
        if !cfg!(target_os = "macos") {
            return None;
        }
        let cores = thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        Self::with_runner((cores / 4).clamp(2, 4), score_photo)
    }

    pub(crate) fn with_runner(
        workers: usize,
        run: fn(&ScoreRequest) -> Result<QualityScore, String>,
    ) -> Option<Self> {
        // The job counts the photo in flight until its outcome arrives, so a
        // panic must still send one.
        let pool = WorkerPool::spawn("score", workers, lower_priority, run, |_| {
            "scoring panicked".into()
        });
        (pool.workers() > 0).then_some(Self {
            pool,
            outstanding: 0,
        })
    }

    /// How many more photos the workers can start right now.
    pub fn capacity(&self) -> usize {
        self.pool.workers().saturating_sub(self.outstanding)
    }

    #[cfg(test)]
    pub fn outstanding(&self) -> usize {
        self.outstanding
    }

    pub fn busy(&self) -> bool {
        self.outstanding > 0
    }

    pub fn submit(&mut self, req: ScoreRequest) {
        if self.pool.submit(req) {
            self.outstanding += 1;
        }
    }

    /// Drain finished photos without blocking.
    pub fn poll(&mut self) -> Vec<ScoreOutcome> {
        let out: Vec<ScoreOutcome> = self
            .pool
            .poll()
            .into_iter()
            .map(|(req, result)| ScoreOutcome {
                path: req.path,
                edits: req.edits,
                result,
            })
            .collect();
        self.outstanding = self.outstanding.saturating_sub(out.len());
        out
    }
}

/// Run the calling worker below the UI and the decode pool. The search
/// indexer runs at this priority too.
pub(crate) fn lower_priority() {
    #[cfg(target_os = "macos")]
    {
        // QOS_CLASS_UTILITY from <sys/qos.h>.
        const QOS_CLASS_UTILITY: u32 = 0x11;
        extern "C" {
            fn pthread_set_qos_class_self_np(qos_class: u32, relative_priority: i32) -> i32;
        }
        // SAFETY: affects only the calling thread; a failure leaves it at its
        // default priority.
        unsafe {
            pthread_set_qos_class_self_np(QOS_CLASS_UTILITY, 0);
        }
    }
    #[cfg(target_os = "linux")]
    {
        // On Linux a nice value belongs to the thread, not the process.
        extern "C" {
            fn nice(inc: i32) -> i32;
        }
        // SAFETY: plain libc call on the calling thread.
        unsafe {
            nice(10);
        }
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
        };
        // SAFETY: the pseudo-handle names the calling thread.
        unsafe {
            SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixed(_: &ScoreRequest) -> Result<QualityScore, String> {
        Ok(QualityScore {
            value: 42,
            basis: crate::scoring::quality::Basis::TechnicalOnly,
            base: None,
            deductions: Vec::new(),
        })
    }

    fn request(name: &str) -> ScoreRequest {
        ScoreRequest {
            path: PathBuf::from(name),
            adj: Adjustments::default(),
            touchups: Vec::new(),
            masks: MaskInput::none(),
            fills: FillInput::none(),
            rot: 0,
            edits: 9,
        }
    }

    #[test]
    fn the_pool_reports_capacity_until_its_outcomes_are_polled() {
        let mut pool = ScorePool::with_runner(2, fixed).expect("threads spawn");
        assert_eq!(pool.capacity(), 2);
        pool.submit(request("a"));
        pool.submit(request("b"));
        assert_eq!(pool.capacity(), 0);
        let mut got = Vec::new();
        let start = std::time::Instant::now();
        while got.len() < 2 && start.elapsed().as_secs() < 10 {
            got.extend(pool.poll());
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(pool.capacity(), 2);
        assert!(!pool.busy());
        assert!(got
            .iter()
            .all(|o| o.edits == 9 && o.result == fixed(&request("x"))));
    }

    #[test]
    fn a_panicking_score_still_reports_and_the_worker_keeps_going() {
        fn panics(req: &ScoreRequest) -> Result<QualityScore, String> {
            if req.path == Path::new("boom") {
                panic!("decoder blew up");
            }
            fixed(req)
        }
        let mut pool = ScorePool::with_runner(1, panics).expect("threads spawn");
        pool.submit(request("boom"));
        pool.submit(request("fine"));
        let mut got = Vec::new();
        let start = std::time::Instant::now();
        while got.len() < 2 && start.elapsed().as_secs() < 10 {
            got.extend(pool.poll());
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(got[0].result.is_err());
        assert!(got[1].result.is_ok());
    }
}
