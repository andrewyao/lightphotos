// SPDX-License-Identifier: MIT OR Apache-2.0

//! The queue behind a per-photo background job: what is waiting, what is on
//! a worker, and how far the run has got.

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};

/// The photos one run of a per-photo job (Score photos, Index for Search)
/// still has to do. A second run while one is going adds to it rather than
/// starting over.
#[derive(Default, Debug)]
pub struct PhotoJob {
    pending: VecDeque<PathBuf>,
    in_flight: HashSet<PathBuf>,
    done: usize,
    failed: usize,
    total: usize,
}

impl PhotoJob {
    /// Queue `paths`, skipping any already waiting or in flight.
    pub fn add(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        let mut queued: HashSet<PathBuf> = self.pending.iter().cloned().collect();
        for p in paths {
            if !self.in_flight.contains(&p) && queued.insert(p.clone()) {
                self.pending.push_back(p);
                self.total += 1;
            }
        }
    }

    /// Move up to `n` waiting photos in flight and return them.
    pub fn take(&mut self, n: usize) -> Vec<PathBuf> {
        let take = n.min(self.pending.len());
        let out: Vec<PathBuf> = self.pending.drain(..take).collect();
        self.in_flight.extend(out.iter().cloned());
        out
    }

    /// Put a taken photo back at the head of the queue, for one whose
    /// inputs aren't ready to submit yet.
    pub fn defer(&mut self, path: &Path) {
        if self.in_flight.remove(path) {
            self.pending.push_front(path.to_path_buf());
        }
    }

    /// Record a photo's outcome. `false` when it is not this job's, such as
    /// a late result from a job that was cancelled.
    pub fn finish(&mut self, path: &Path, ok: bool) -> bool {
        if !self.in_flight.remove(path) {
            return false;
        }
        self.done += 1;
        if !ok {
            self.failed += 1;
        }
        true
    }

    pub fn is_finished(&self) -> bool {
        self.pending.is_empty() && self.in_flight.is_empty()
    }

    /// `(done, total)`.
    pub fn progress(&self) -> (usize, usize) {
        (self.done, self.total)
    }

    pub fn failed(&self) -> usize {
        self.failed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn a_job_hands_out_no_more_than_it_is_asked_for() {
        let mut job = PhotoJob::default();
        job.add(paths(&["a", "b", "c", "d", "e"]));
        assert_eq!(job.take(2), paths(&["a", "b"]));
        assert!(job.take(0).is_empty());
        assert!(job.finish(Path::new("a"), true));
        assert_eq!(job.take(1), paths(&["c"]));
        assert_eq!(job.progress(), (1, 5));
    }

    #[test]
    fn a_second_submission_skips_photos_already_queued_or_in_flight() {
        let mut job = PhotoJob::default();
        job.add(paths(&["a", "b", "c"]));
        job.take(1);
        job.add(paths(&["a", "c", "d"]));
        assert_eq!(job.progress(), (0, 4));
        assert_eq!(job.take(9), paths(&["b", "c", "d"]));
    }

    #[test]
    fn adding_a_whole_large_folder_at_once_stays_linear() {
        // A quadratic scan of the queue takes minutes at this size.
        let mut job = PhotoJob::default();
        let folder = || (0..100_000).map(|i| PathBuf::from(format!("/photos/IMG_{i}.jpg")));
        job.add(folder());
        job.add(folder());
        assert_eq!(job.progress(), (0, 100_000));
        assert_eq!(job.take(1), paths(&["/photos/IMG_0.jpg"]));
    }

    #[test]
    fn a_photo_finished_and_resubmitted_is_scored_again() {
        let mut job = PhotoJob::default();
        job.add(paths(&["a"]));
        job.take(1);
        job.finish(Path::new("a"), true);
        job.add(paths(&["a"]));
        assert_eq!(job.take(1), paths(&["a"]));
        assert_eq!(job.progress(), (1, 2));
    }

    #[test]
    fn a_result_the_job_never_handed_out_is_refused() {
        let mut job = PhotoJob::default();
        job.add(paths(&["a"]));
        assert!(
            !job.finish(Path::new("a"), true),
            "still waiting, not in flight"
        );
        assert!(!job.finish(Path::new("z"), true));
        assert_eq!(job.progress(), (0, 1));
    }

    #[test]
    fn failures_count_as_done_and_are_tallied() {
        let mut job = PhotoJob::default();
        job.add(paths(&["a", "b"]));
        job.take(2);
        job.finish(Path::new("a"), false);
        job.finish(Path::new("b"), true);
        assert!(job.is_finished());
        assert_eq!((job.progress(), job.failed()), ((2, 2), 1));
    }
}
