// SPDX-License-Identifier: MIT OR Apache-2.0

//! Send to Apple Photos: gives the selection's edited photos their edited
//! version in Photos and, if ticked, makes its Picks favorites. Photos keeps
//! every original. The export workers render the versions into a temporary
//! folder, then one thread hands them all to Photos in one change.

use super::*;

use std::sync::mpsc::{Receiver, TryRecvError};

use crate::apple_photos as photos;
use crate::export::{ExportDest, ExportLanding, ExportOutcome, ExportSettings};

/// What the open dialog asks about.
pub(crate) struct SendForm {
    /// How many photos get an edited version.
    pub(crate) edited: usize,
    /// How many Picks the selection has.
    pub(crate) picks: usize,
    pub(crate) favorites: bool,
    /// How many of `edited` have edits made in Photos, which this replaces.
    /// `None` while Photos is asked.
    pub(crate) replaces: Option<usize>,
    asked: Option<Receiver<usize>>,
}

/// A send under way.
pub(super) struct Sending {
    total: usize,
    done: usize,
    changes: Vec<photos::Change>,
    /// Why the last photo that failed did.
    failed: Option<String>,
    failures: usize,
    dir: PathBuf,
    written: Option<Receiver<Result<(), String>>>,
}

impl Drop for Sending {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_dir_all(&self.dir) {
            if e.kind() != std::io::ErrorKind::NotFound {
                eprintln!("[apple-photos] {}: {e}", self.dir.display());
            }
        }
    }
}

/// The selection sorted into what Photos should do with it.
struct Batch {
    edited: Vec<PathBuf>,
    picks: Vec<PathBuf>,
}

impl App {
    /// Whether the open folder is Apple Photos, so its photos can go back.
    pub(crate) fn send_to_photos_offered(&self) -> bool {
        self.playlist
            .as_ref()
            .is_some_and(|pl| photos::in_mirror(pl.dir()))
    }

    pub(crate) fn sending_to_photos(&self) -> bool {
        self.apple_photos.sending.is_some()
    }

    fn has_any_edit(&self, path: &Path) -> bool {
        self.edits.get(path).is_some_and(|a| !a.is_identity())
            || self.touchups.get(path).is_some_and(|t| !t.is_empty())
            || self.masks.get(path).is_some_and(|m| !m.is_empty())
            || self.rotations.get(path).is_some_and(|r| *r != 0)
            || !self.folder_store.fills(path).is_empty()
    }

    fn photos_batch(&self) -> Batch {
        let mut paths = self.action_paths();
        paths.retain(|p| photos::in_mirror(p));
        let edited = paths.iter().filter(|p| self.has_any_edit(p)).cloned();
        let edited = edited.collect();
        paths.retain(|p| self.flag_of(p) == Some(crate::sidecar::Flag::Pick));
        Batch {
            edited,
            picks: paths,
        }
    }

    /// Why nothing can be sent right now.
    fn send_blocker(&self) -> Option<&'static str> {
        let t = crate::i18n::t();
        if self.export_busy() {
            return Some(t.export_in_progress);
        }
        if self.folder_store_loading() {
            return Some(t.export_edits_loading);
        }
        self.coverage
            .any_pending(self.action_path_refs(), &self.masks, &self.detections)
            .then_some(t.export_masks_detecting)
    }

    /// Open the dialog, and ask Photos which photos it would replace edits
    /// of.
    pub(super) fn request_send_to_photos(&mut self) {
        if !self.send_to_photos_offered() {
            return;
        }
        let batch = self.photos_batch();
        let nothing = batch.edited.is_empty() && batch.picks.is_empty();
        let blocker = self
            .send_blocker()
            .or(nothing.then_some(crate::i18n::t().send_nothing));
        if let Some(why) = blocker {
            self.set_status(StatusKind::Info, why.into());
            self.request_redraw();
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let edited = batch.edited.clone();
        let spawned = std::thread::Builder::new()
            .name("apple-photos-edits".into())
            .spawn(move || {
                let _ = tx.send(photos::count_edited(&edited).unwrap_or_else(|e| {
                    eprintln!("[apple-photos] looking for edits: {e}");
                    // Warn rather than replace edits unsaid.
                    edited.len()
                }));
            });
        self.apple_photos.form = Some(SendForm {
            edited: batch.edited.len(),
            picks: batch.picks.len(),
            favorites: batch.edited.is_empty(),
            replaces: spawned.is_err().then_some(batch.edited.len()),
            asked: spawned.is_ok().then_some(rx),
        });
        self.pending_confirm = Some(PendingConfirm::Bulk(ui::BulkKind::SendToPhotos));
        self.request_redraw();
    }

    pub(crate) fn send_form(&self) -> Option<&SendForm> {
        self.apple_photos.form.as_ref()
    }

    pub(super) fn set_send_favorites(&mut self, on: bool) {
        if let Some(form) = &mut self.apple_photos.form {
            form.favorites = on;
        }
        self.request_redraw();
    }

    /// Whether the dialog's Send would do something yet.
    pub(crate) fn send_ready(&self) -> bool {
        self.send_form()
            .is_some_and(|f| f.replaces.is_some() && (f.edited > 0 || (f.favorites && f.picks > 0)))
    }

    /// Render the edited versions, which [`Self::on_versions_rendered`] then
    /// sends.
    pub(super) fn send_to_photos(&mut self) {
        let Some(form) = self.apple_photos.form.take() else {
            return;
        };
        if let Some(why) = self.send_blocker() {
            self.set_status(StatusKind::Error, why.into());
            return;
        }
        let batch = self.photos_batch();
        let dir = std::env::temp_dir().join(format!("lightphotos-send-{}", std::process::id()));
        // Full size, and with everything the original says about itself: the
        // photo stays in the user's own library.
        let mut output = ExportSettings::default().output();
        output.keep.location = true;
        output.keep.identity = true;
        let favorites = match form.favorites {
            true => batch.picks,
            false => Vec::new(),
        };
        let mut sending = Sending {
            total: batch.edited.len(),
            done: 0,
            changes: Vec::new(),
            failed: None,
            failures: 0,
            dir,
            written: None,
        };
        for path in favorites {
            sending.changes.push(photos::Change {
                path,
                version: None,
                favorite: true,
            });
        }
        if let Err(e) = std::fs::create_dir_all(&sending.dir) {
            let text = (crate::i18n::t().send_failed)(&e.to_string());
            self.set_status(StatusKind::Error, text);
            return;
        }
        for (i, src) in batch.edited.into_iter().enumerate() {
            let dest = ExportDest::Folder(sending.dir.join(format!("{i}.jpg")));
            self.submit_export(src, dest, output.clone());
        }
        let total = sending.total;
        self.apple_photos.sending = Some(sending);
        if total == 0 {
            self.write_to_photos();
        } else {
            let text = (crate::i18n::t().exporting)(0, total);
            self.set_status(StatusKind::Progress, text);
        }
        self.request_redraw();
    }

    /// Take the versions the export workers finished. The last one starts
    /// the write.
    pub(super) fn on_versions_rendered(&mut self, outcomes: Vec<ExportOutcome>) {
        let Some(sending) = &mut self.apple_photos.sending else {
            return;
        };
        for ExportOutcome { src, result } in outcomes {
            sending.done += 1;
            match result {
                Ok(ExportLanding::File(version)) => {
                    match sending.changes.iter_mut().find(|c| c.path == src) {
                        Some(change) => change.version = Some(version),
                        None => sending.changes.push(photos::Change {
                            path: src,
                            version: Some(version),
                            favorite: false,
                        }),
                    }
                }
                Ok(ExportLanding::Asset { .. }) => {}
                Err(e) => {
                    eprintln!("[apple-photos] rendering {}: {e}", src.display());
                    sending.failures += 1;
                    sending.failed = Some(e);
                }
            }
        }
        let (done, total) = (sending.done, sending.total);
        if done >= total {
            self.write_to_photos();
        } else {
            let text = (crate::i18n::t().exporting)(done, total);
            self.set_status(StatusKind::Progress, text);
        }
    }

    fn write_to_photos(&mut self) {
        let Some(sending) = &mut self.apple_photos.sending else {
            return;
        };
        if sending.changes.is_empty() {
            self.finish_send(Ok(()));
            return;
        }
        let changes = sending.changes.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("apple-photos-send".into())
            .spawn(move || {
                let _ = tx.send(photos::send(&changes));
            });
        match spawned {
            Ok(_) => {
                sending.written = Some(rx);
                let text = crate::i18n::t().sending_to_photos;
                self.set_status(StatusKind::Progress, text.into());
            }
            Err(e) => self.finish_send(Err(e.to_string())),
        }
    }

    fn finish_send(&mut self, result: Result<(), String>) {
        let Some(mut sending) = self.apple_photos.sending.take() else {
            return;
        };
        let t = crate::i18n::t();
        let sent = sending.changes.len();
        let (kind, text) = match (result, sending.failed.take()) {
            (Err(e), _) => (StatusKind::Error, (t.send_failed)(&e)),
            (Ok(()), None) => (StatusKind::Success, (t.sent_to_photos)(sent)),
            (Ok(()), Some(e)) => (
                StatusKind::Error,
                (t.sent_partial)(sent, sent + sending.failures, &e),
            ),
        };
        self.set_status(kind, text);
        self.request_redraw();
    }

    /// Take what Photos answered. Returns whether an answer is still due.
    pub(super) fn poll_send(&mut self) -> bool {
        if self.pending_confirm != Some(PendingConfirm::Bulk(ui::BulkKind::SendToPhotos)) {
            self.apple_photos.form = None;
        }
        let mut waiting = false;
        if let Some(form) = &mut self.apple_photos.form {
            if let Some(rx) = &form.asked {
                match rx.try_recv() {
                    Err(TryRecvError::Empty) => waiting = true,
                    answer => {
                        form.replaces = Some(answer.unwrap_or(form.edited));
                        form.asked = None;
                        self.request_redraw();
                    }
                }
            }
        }
        let written = self.apple_photos.sending.as_ref();
        if let Some(rx) = written.and_then(|s| s.written.as_ref()) {
            match rx.try_recv() {
                Err(TryRecvError::Empty) => waiting = true,
                Err(TryRecvError::Disconnected) => {
                    self.finish_send(Err("the send stopped".into()));
                }
                Ok(result) => self.finish_send(result),
            }
        }
        waiting
    }
}

#[cfg(test)]
mod tests {
    use super::super::apple_photos::tests::{browsing, until, TWO};
    use super::*;
    use crate::apple_photos::kit;
    use crate::sidecar::Flag;

    /// The month open with both photos selected: the first edited, the
    /// second a Pick.
    fn ready() -> App {
        let mut app = browsing(2);
        app.start_exporter();
        let paths = app.playlist.as_ref().unwrap().entries().to_vec();
        app.rotations.insert(paths[0].clone(), 1);
        app.folder_store.set_flag(&paths[1], Some(Flag::Pick));
        app.selected = (0..2).collect();
        app
    }

    fn open_dialog(app: &mut App) {
        app.request_bulk(ui::BulkKind::SendToPhotos);
        until(app, "Photos is asked", |a| {
            a.send_form().is_some_and(|f| f.replaces.is_some())
        });
    }

    #[test]
    fn sending_gives_photos_the_edited_version_and_favorites_when_ticked() {
        let _turn = kit::only(TWO);
        kit::library().edited = 1;
        let mut app = ready();
        open_dialog(&mut app);
        let form = app.send_form().unwrap();
        assert_eq!((form.edited, form.picks), (1, 1));
        assert_eq!(form.replaces, Some(1), "the dialog warns");
        assert!(!form.favorites, "off until the user ticks it");
        app.set_send_favorites(true);
        app.confirm_pending();
        assert!(app.export_busy());
        until(&mut app, "the send ends", |a| !a.sending_to_photos());
        let mut sent = kit::library().sent.clone();
        sent.sort();
        assert_eq!(
            sent,
            [
                (TWO[0].0.to_string(), true, false),
                (TWO[1].0.to_string(), false, true),
            ]
        );
        assert!(matches!(app.status(), Some((StatusKind::Success, _))));
    }

    #[test]
    fn nothing_is_sent_without_the_users_yes() {
        let _turn = kit::only(TWO);
        let mut app = ready();
        open_dialog(&mut app);
        app.cancel_pending();
        app.poll_apple_photos();
        assert!(app.send_form().is_none());
        app.send_to_photos();
        assert!(!app.sending_to_photos());
        assert!(kit::library().sent.is_empty());
    }

    #[test]
    fn a_photo_that_cannot_render_is_reported_and_the_rest_go() {
        let _turn = kit::only(TWO);
        kit::library().original = Err("offline".into());
        let mut app = ready();
        open_dialog(&mut app);
        app.set_send_favorites(true);
        app.confirm_pending();
        until(&mut app, "the send ends", |a| !a.sending_to_photos());
        assert_eq!(kit::library().sent, [(TWO[1].0.to_string(), false, true)]);
        assert!(app.status_text().is_some_and(|s| s.contains("offline")));
    }
}
