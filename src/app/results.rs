// SPDX-License-Identifier: MIT OR Apache-2.0

//! The page a search of the whole catalog opens: its photos, from every
//! folder, best match first. They take stars, flags and labels, and are
//! exported from here; developing one means going to its folder. Leaving puts
//! back the folder that was open, as it was.

use super::*;

/// The page on show. There is one exactly while the playlist has no folder.
#[cfg(not(target_arch = "wasm32"))]
pub(super) struct ResultsPage {
    /// What was searched for.
    text: String,
    /// The page's own order. The Grid's is the folders', and is remembered.
    pub(super) order: SortOrder,
    /// The folder the user came from, as they left it. `None` from the home
    /// page.
    back: Option<Return>,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone)]
pub(super) struct Return {
    dir: PathBuf,
    place: Place,
}

/// What was selected in the Grid, by path, and where it was scrolled.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone)]
struct Place {
    cursor: Option<PathBuf>,
    selected: Vec<PathBuf>,
    scroll: GridScroll,
}

/// Where the Grid scrolls on its next frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum GridScroll {
    /// The top, or as far down as shows a newly selected photo.
    Top,
    /// Exactly there, though the selected photo be out of view.
    #[cfg_attr(
        target_arch = "wasm32",
        allow(dead_code, reason = "only a search's page puts a place back")
    )]
    To(f32),
    #[cfg_attr(
        target_arch = "wasm32",
        allow(dead_code, reason = "only a search's photo is gone to")
    )]
    ToCursor,
}

impl App {
    /// The open folder. `None` on the home page and on a search's page.
    pub(crate) fn open_dir(&self) -> Option<&Path> {
        self.playlist.as_ref()?.dir()
    }

    /// Whether the photos on show are a catalog search's.
    pub(crate) fn on_results(&self) -> bool {
        self.playlist.as_ref().is_some_and(|pl| pl.dir().is_none())
    }

    /// Whether the photos on show take a star, flag or label now. A search's
    /// do, though they take no other edit.
    pub(crate) fn can_mark(&self) -> bool {
        self.mark_refused_text().is_none()
    }

    /// Why a star, flag or label is refused now, if it is.
    pub(super) fn mark_refused_text(&self) -> Option<String> {
        #[cfg(not(target_arch = "wasm32"))]
        if self.on_results() {
            let loaded = self.folder_store.results_loaded();
            return (!loaded).then(|| crate::i18n::t().folder_opening.to_string());
        }
        self.edit_refused_text()
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl App {
    /// Show `photos`, a search's, best first; they lie in `folders`.
    /// Searching again from the page keeps its order, what is selected and
    /// the way back. The same search again, now that more is indexed, also
    /// keeps the scroll and the undo steps.
    pub(super) fn show_results(
        &mut self,
        photos: Vec<PathBuf>,
        folders: HashSet<crate::sidecar::FolderKey>,
    ) {
        let same = |pl: &Playlist| pl.dir().is_none() && pl.entries() == photos;
        if self.playlist.as_ref().is_some_and(same) {
            return;
        }
        let place = self.place();
        let text = self.search_text().unwrap_or_default().to_string();
        let again = self.results.as_ref().is_some_and(|p| p.text == text);
        let mut page = self.results.take().unwrap_or_else(|| ResultsPage {
            text: String::new(),
            order: SortOrder::by(GridSort::Match),
            back: self.open_dir().map(|dir| Return {
                dir: dir.to_path_buf(),
                place: place.clone(),
            }),
        });
        let playlist = Playlist::of_photos(photos);
        page.text = text;
        let history = again.then(|| std::mem::take(&mut self.history));
        self.teardown_loupe_state();
        self.clear_folder_edit_state();
        self.leave_folder_for(&playlist);
        self.request_results_load(&playlist, folders);
        self.playlist = Some(playlist);
        self.results = Some(page);
        self.reset_eyes_filter();
        self.mode = ViewMode::Grid;
        self.recompute_visible();
        self.select_place(&place);
        self.start_grid(if again { place.scroll } else { GridScroll::Top });
        if let Some(history) = history {
            self.history = history;
        }
        self.normalize_focus();
        self.update_window_title();
    }

    /// Leave the page for where the user came from: that folder as it was, or
    /// the home page.
    pub(crate) fn leave_results(&mut self) {
        let Some(page) = &self.results else {
            return;
        };
        let back = page.back.clone();
        if let Some(back) = back.filter(|b| self.catalog.contains(&b.dir)) {
            self.return_to(back);
        }
        // There was no folder, or it is gone.
        if self.on_results() {
            self.close_folder();
        }
    }

    /// Open the folder the photo on show or under the cursor is in, with it
    /// selected.
    pub(crate) fn go_to_folder(&mut self) {
        let Some(photo) = self.selected_path().filter(|_| self.on_results()) else {
            return;
        };
        let Some(dir) = photo.parent().map(Path::to_path_buf) else {
            return;
        };
        self.return_to(Return {
            dir,
            place: Place {
                selected: vec![photo.clone()],
                cursor: Some(photo),
                scroll: GridScroll::ToCursor,
            },
        });
    }

    fn return_to(&mut self, back: Return) {
        self.reveal_folder(&back.dir);
        self.open_folder(back.dir.clone());
        if self.on_results() {
            return;
        }
        self.put_back(&back.place);
        self.returning = Some(back);
    }

    /// Put the place back once more now that its folder's sidecars have
    /// landed, since a filter hid photos it now shows. Not once the user has
    /// moved on.
    pub(super) fn finish_return(&mut self) {
        let Some(back) = self.returning.take() else {
            return;
        };
        let moved = self.mode != ViewMode::Grid
            || self
                .selected_path()
                .is_some_and(|p| Some(p) != back.place.cursor);
        if self.open_dir() == Some(back.dir.as_path()) && !moved {
            self.put_back(&back.place);
        }
    }

    fn put_back(&mut self, place: &Place) {
        self.select_place(place);
        self.grid_scroll = Some(place.scroll);
        self.request_redraw();
    }

    fn place(&self) -> Place {
        Place {
            cursor: self.selected_path(),
            selected: self
                .selected
                .iter()
                .filter_map(|&pos| self.playlist.as_ref()?.entry(*self.visible.get(pos)?))
                .map(Path::to_path_buf)
                .collect(),
            scroll: GridScroll::To(crate::ui::grid_offset(&self.egui_ctx)),
        }
    }

    /// Select what `place` had selected, of what is on show. A photo in a
    /// collapsed stack selects the stack.
    fn select_place(&mut self, place: &Place) {
        self.clear_selection();
        let cell = |app: &App, photo: &PathBuf| {
            let idx = app.playlist.as_ref()?.index_of_photo(photo)?;
            match app.place_of(idx) {
                nav::Place::Cell(pos) | nav::Place::Hidden(pos) => Some(pos),
                nav::Place::Gone => None,
            }
        };
        let cells: Vec<usize> = place
            .selected
            .iter()
            .filter_map(|p| cell(self, p))
            .collect();
        if let Some(pos) = place.cursor.as_ref().and_then(|p| cell(self, p)) {
            self.select_single(pos);
        }
        self.selected.extend(cells);
    }
}

#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
pub(super) mod tests {
    use super::*;
    use crate::app::search::SearchScope;
    use crate::app::test_support::{
        load_folder, settled_at, temp_folder, visible_names, wait_for_folder_store,
    };
    use crate::command::{Command, CommandError, Photos, PhotosParams, RateParams, Stars};
    use crate::jobs::query::Matches;
    use crate::persist::folder_store::HeldBy;
    use crate::sidecar::{read_record, FolderKey, FolderLock, Writer};
    use std::time::Duration;
    use winit::keyboard::KeyCode;

    /// A catalog of one root over the folders `a` and `b`, each with the
    /// photos `0.jpg` and `1.jpg`.
    pub(in crate::app) struct Two {
        pub(in crate::app) app: App,
        root: PathBuf,
        pub(in crate::app) a: Vec<PathBuf>,
        pub(in crate::app) b: Vec<PathBuf>,
    }

    impl Drop for Two {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    impl Two {
        pub(in crate::app) fn new(tag: &str) -> Two {
            let root = temp_folder(tag);
            let photos = |name: &str| {
                let dir = root.join(name);
                std::fs::create_dir(&dir).unwrap();
                ["0.jpg", "1.jpg"]
                    .map(|n| {
                        let photo = dir.join(n);
                        std::fs::write(&photo, []).unwrap();
                        photo
                    })
                    .to_vec()
            };
            let (a, b) = (photos("a"), photos("b"));
            let mut app = App::new(None);
            app.add_root(&root);
            load_folder(&mut app, &root.join("a"));
            Two { app, root, a, b }
        }

        /// Search the catalog and land `photos` as the answer.
        pub(in crate::app) fn search(&mut self, photos: &[&PathBuf]) {
            self.land(photos);
            wait_for_folder_store(&mut self.app);
        }

        fn land(&mut self, photos: &[&PathBuf]) {
            let id = self.app.pretend_search_of("a cat", SearchScope::Catalog);
            let matches = Matches {
                photos: photos.iter().map(|&p| p.clone()).collect(),
                folders: photos
                    .iter()
                    .filter_map(|p| FolderKey::of_photo(p))
                    .collect(),
                ..Matches::default()
            };
            self.app.land_search(id, Ok(matches));
        }

        fn flush(&mut self) {
            self.app
                .folder_store
                .flush_blocking(Duration::from_secs(10));
        }
    }

    fn rating(photo: &Path) -> Option<u8> {
        read_record(photo).unwrap().rating
    }

    /// Rate `photo` as another program would have before the search.
    fn save_rating(photo: &Path, stars: u8) {
        let rec = crate::sidecar::ImageRecord {
            rating: Some(stars),
            ..Default::default()
        };
        crate::sidecar::write_record(photo, &rec).unwrap();
    }

    fn rate(stars: u8) -> Command {
        Command::Rate(RateParams {
            stars: Stars::try_from(stars).unwrap(),
            advance: false,
            photos: Photos::Selected,
        })
    }

    #[test]
    fn photos_with_one_name_keep_their_own_marks() {
        let mut two = Two::new("results-names");
        save_rating(&two.b[0], 2);
        let (a, b) = (two.a[0].clone(), two.b[0].clone());
        two.search(&[&b, &a]);
        assert_eq!(
            [&a, &b].map(|p| two.app.ratings.get(p).copied()),
            [None, Some(2)]
        );
        assert_eq!(two.app.selected_path(), None);

        two.app.select_single(1);
        assert_eq!(two.app.selected_path().as_ref(), Some(&a));
        two.app.handle_key(KeyCode::Digit4);
        two.flush();
        assert_eq!((rating(&a), rating(&b)), (Some(4), Some(2)));

        two.app.run(Command::Undo).unwrap();
        two.flush();
        assert_eq!((rating(&a), rating(&b)), (None, Some(2)));
    }

    #[test]
    fn a_whole_selection_is_marked_again_and_again_before_a_write_lands() {
        let mut two = Two::new("results-batch");
        let all: Vec<PathBuf> = two.a.iter().chain(&two.b).cloned().collect();
        two.search(&all.iter().collect::<Vec<_>>());
        two.app.selected = (0..4).collect();
        two.app.sel = Some(0);
        for key in [KeyCode::Digit4, KeyCode::Digit5, KeyCode::Digit3] {
            two.app.handle_key(key);
        }
        assert_eq!(two.app.folder_store.take_refused_by(), None);
        two.flush();
        assert!(all.iter().all(|p| rating(p) == Some(3)));
    }

    #[test]
    fn the_same_search_again_keeps_the_place_and_the_undo_steps() {
        let mut two = Two::new("results-again");
        let (a, b0, b1) = (two.a[0].clone(), two.b[0].clone(), two.b[1].clone());
        two.search(&[&a, &b0]);
        two.app.select_single(1);
        two.app.handle_key(KeyCode::Digit4);
        two.search(&[&b1, &a, &b0]);
        assert_eq!(two.app.selected_path(), Some(b0.clone()));
        assert_eq!(two.app.ratings.get(&b0), Some(&4));
        two.app.run(Command::Undo).unwrap();
        two.flush();
        assert_eq!(rating(&b0), None);
    }

    #[test]
    fn saved_edits_come_with_the_photos() {
        let mut two = Two::new("results-edits");
        let b = two.b[0].clone();
        let rec = crate::sidecar::ImageRecord {
            rotation: 1,
            adjustments: crate::develop::Adjustments {
                exposure: 0.5,
                ..Default::default()
            },
            ..Default::default()
        };
        crate::sidecar::write_record(&b, &rec).unwrap();
        let a = two.a[0].clone();
        two.search(&[&a, &b]);
        assert_eq!(two.app.rotations.get(&b), Some(&1));
        assert_eq!(two.app.edits.get(&b).map(|e| e.exposure), Some(0.5));
        assert_eq!(two.app.rotations.get(&a), None);
    }

    #[test]
    fn derived_files_are_written_again_after_the_page_closes() {
        let mut two = Two::new("results-derived");
        let b = two.b[0].clone();
        let key = FolderKey::of_photo(&b).unwrap();
        two.search(&[&b]);
        assert!(two.app.folder_store.read_only_folders().contains(&key));
        assert!(two.app.coverage.in_memory_for(&b));
        two.app.select_single(0);
        two.app.go_to_folder();
        wait_for_folder_store(&mut two.app);
        assert!(!two.app.folder_store.read_only_folders().contains(&key));
        assert!(!two.app.coverage.in_memory_for(&b));
    }

    #[test]
    fn a_search_from_the_loupe_opens_the_page_and_an_empty_one_leaves_it() {
        if !crate::app::SEARCH_OFFERED {
            return;
        }
        let mut two = Two::new("results-loupe");
        two.app.set_search_on(true);
        two.app.answer_search_question(false);
        two.app.select_single(1);
        two.app.enter_loupe();
        two.app.search_catalog("a cat");
        assert_eq!(two.app.mode(), ViewMode::Grid);
        assert_eq!(two.app.search_text_in(SearchScope::Catalog), Some("a cat"));
        assert_eq!(two.app.search_text_in(SearchScope::Folder), None);
        let b = two.b[0].clone();
        two.search(&[&b]);
        two.app.select_single(0);
        two.app.enter_loupe();
        two.app.search_catalog("");
        wait_for_folder_store(&mut two.app);
        assert_eq!(two.app.selected_path().as_ref(), Some(&two.a[1]));
    }

    #[test]
    fn emptying_the_catalog_field_leaves_a_folders_search_alone() {
        let mut two = Two::new("results-two-fields");
        two.app.pretend_search_of("a dog", SearchScope::Folder);
        two.app.search_catalog("");
        assert_eq!(two.app.search_text_in(SearchScope::Folder), Some("a dog"));
    }

    #[test]
    fn a_catalog_search_says_it_is_searching_once() {
        if !crate::app::SEARCH_OFFERED {
            return;
        }
        let mut two = Two::new("results-searching");
        let says = |app: &mut App| {
            let painted = settled_at(app, egui::vec2(1200.0, 800.0));
            let searching = crate::i18n::t().searching;
            painted.texts().iter().filter(|t| **t == searching).count()
        };
        two.app.pretend_search_of("a cat", SearchScope::Catalog);
        assert_eq!(says(&mut two.app), 1);
        two.app.pretend_search_of("a cat", SearchScope::Folder);
        assert_eq!(says(&mut two.app), 1);
    }

    #[test]
    fn the_catalog_field_keeps_its_text_when_another_folder_opens() {
        if !crate::app::SEARCH_OFFERED {
            return;
        }
        let mut two = Two::new("results-keeps-text");
        let shows = |app: &mut App| settled_at(app, egui::vec2(1200.0, 800.0)).has("a cat");
        let (a, b) = (two.a[0].clone(), two.b[0].clone());
        two.search(&[&b]);
        assert!(shows(&mut two.app));
        load_folder(&mut two.app, b.parent().unwrap());
        assert!(shows(&mut two.app));
        assert_eq!(two.app.search_text(), None, "the search itself is over");
        load_folder(&mut two.app, a.parent().unwrap());
        assert!(shows(&mut two.app));

        // The field's own × empties it and leaves the folder open.
        two.app.search_catalog("");
        assert!(!shows(&mut two.app));
        assert_eq!(two.app.open_dir(), a.parent());

        // Esc on the page ends the search, text and all.
        two.search(&[&b]);
        two.app.handle_key(KeyCode::Escape);
        wait_for_folder_store(&mut two.app);
        assert!(!shows(&mut two.app));
    }

    #[test]
    fn searching_the_catalog_while_search_is_off_asks_to_turn_it_on() {
        if !crate::app::SEARCH_OFFERED {
            return;
        }
        let mut two = Two::new("results-off");
        two.app.set_search_on(false);
        two.app.search_catalog("a cat");
        assert!(matches!(
            two.app.search_question(),
            Some(crate::app::SearchQuestion::TurnOn)
        ));
        assert_eq!(two.app.search_text(), None);
    }

    #[test]
    fn a_search_from_the_home_page_goes_back_to_it() {
        if !crate::app::SEARCH_OFFERED {
            return;
        }
        let mut two = Two::new("results-from-home");
        two.app.close_folder();
        let home = settled_at(&mut two.app, egui::vec2(1200.0, 800.0));
        assert!(
            home.has(crate::i18n::t().search_all_folders),
            "the field is there"
        );
        let b = two.b[0].clone();
        two.search(&[&b]);
        assert_eq!(visible_names(&two.app), ["0.jpg"]);
        two.app.handle_key(KeyCode::Escape);
        assert!(two.app.playlist.is_none());
    }

    #[test]
    fn only_marks_are_taken() {
        let mut two = Two::new("results-marks");
        let b = two.b[0].clone();
        two.search(&[&b]);
        two.app.select_single(0);
        for cmd in [
            Command::PasteSettings(PhotosParams::default()),
            Command::Reset(PhotosParams::default()),
        ] {
            let ran = two.app.run(cmd);
            assert!(
                matches!(&ran, Err(CommandError::Failed { reason })
                    if reason == crate::i18n::t().results_no_edit),
                "{ran:?}"
            );
        }
        two.app
            .apply_ui_actions(vec![crate::ui::UiAction::Rotate(true)]);
        two.app.handle_key(KeyCode::Delete);
        two.flush();
        assert!(b.exists());
        assert!(!b
            .parent()
            .unwrap()
            .join(crate::sidecar::SIDECAR_DIR)
            .exists());
        assert!(two.app.run(rate(3)).is_ok());
        two.flush();
        assert_eq!(rating(&b), Some(3));
    }

    #[test]
    fn a_folder_another_program_holds_refuses_the_mark_and_says_who() {
        let mut two = Two::new("results-held");
        let (a, b) = (two.a[0].clone(), two.b[0].clone());
        let other = FolderLock::try_acquire(b.parent().unwrap(), Writer::Mcp).unwrap();
        two.search(&[&b, &a]);
        two.app.select_single(0);
        two.app.handle_key(KeyCode::Digit4);
        two.app.revert_refused_edits();
        assert_eq!(two.app.ratings.get(&b), None, "put back");
        assert_eq!(
            two.app.status_text(),
            Some(HeldBy::Mcp(std::process::id()).read_only_text().as_str())
        );
        two.flush();
        assert_eq!(rating(&b), None);

        two.app.select_single(1);
        two.app.handle_key(KeyCode::Digit5);
        two.flush();
        assert_eq!(rating(&a), Some(5), "the other folder is free");

        drop(other);
        two.app.select_single(0);
        two.app.handle_key(KeyCode::Digit4);
        two.flush();
        assert_eq!(rating(&b), Some(4), "tried again once it is free");
    }

    #[test]
    fn a_refused_mark_fails_and_leaves_no_undo_step() {
        let mut two = Two::new("results-held-undo");
        let (a, b) = (two.a[0].clone(), two.b[0].clone());
        let _other = FolderLock::try_acquire(b.parent().unwrap(), Writer::Mcp).unwrap();
        two.search(&[&b, &a]);
        two.app.select_single(1);
        two.app.run(rate(5)).unwrap();
        two.app.select_single(0);
        assert!(matches!(
            two.app.run(rate(4)),
            Err(CommandError::Failed { .. })
        ));
        assert_eq!(two.app.ratings.get(&b), None);
        two.app.run(Command::Undo).unwrap();
        two.flush();
        assert_eq!(rating(&a), None, "undo took back the mark that was made");
    }

    #[test]
    fn a_fill_that_lands_on_the_page_is_discarded_and_says_so() {
        let mut two = Two::new("results-fill");
        let (a, b) = (two.a[0].clone(), two.b[0].clone());
        two.search(&[&a, &b]);
        two.app.land_fill_for_test(&a);
        assert!(two.app.fills_of(&a).is_empty());
        assert_eq!(
            two.app.status_text(),
            Some(crate::i18n::t().fill_discarded_folder_changed)
        );
    }

    #[test]
    fn go_to_folder_in_the_menu_takes_the_photo_clicked() {
        let mut two = Two::new("results-menu");
        let (a, b) = (two.a[0].clone(), two.b[1].clone());
        two.search(&[&a, &b]);
        two.app.selected = (0..2).collect();
        two.app.sel = Some(1);
        let window = egui::vec2(1100.0, 800.0);
        // What a cell shows before its thumbnail, the first cell's first.
        let at = settled_at(&mut two.app, window).pos_of("…");
        let click = |pos, button| {
            let press = |pressed| egui::Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            vec![egui::Event::PointerMoved(pos), press(true), press(false)]
        };
        let right = click(at, egui::PointerButton::Secondary);
        let _ = crate::app::test_support::frame(&mut two.app, right);
        let item = settled_at(&mut two.app, window).pos_of_near("Go to Folder", at);
        let left = click(item, egui::PointerButton::Primary);
        let (actions, _) = crate::app::test_support::frame(&mut two.app, left);
        assert!(
            matches!(
                actions[..],
                [
                    crate::ui::UiAction::Select(0),
                    crate::ui::UiAction::GoToFolder
                ]
            ),
            "{} actions",
            actions.len()
        );
    }

    /// The Grid drawn once, as a frame does.
    fn draw(app: &mut App) -> f32 {
        let ctx = app.egui_ctx.clone();
        let _ = settled_at(app, egui::vec2(1100.0, 800.0));
        crate::ui::grid_offset(&ctx)
    }

    #[test]
    fn leaving_puts_the_scroll_back_with_the_selected_photo_out_of_view() {
        let root = temp_folder("results-scroll");
        for i in 0..400 {
            std::fs::write(root.join(format!("{i:03}.jpg")), []).unwrap();
        }
        let mut app = App::new(None);
        app.add_root(&root);
        load_folder(&mut app, &root);
        app.select_single(3);
        draw(&mut app);
        app.grid_scroll = Some(GridScroll::To(2000.0));
        draw(&mut app);
        let before = draw(&mut app);
        assert!(before > 1000.0, "{before}");
        let photo = root.join("000.jpg");
        let id = app.pretend_search_of("a cat", SearchScope::Catalog);
        let matches = Matches {
            folders: FolderKey::of_photo(&photo).into_iter().collect(),
            photos: vec![photo],
            ..Matches::default()
        };
        app.land_search(id, Ok(matches));
        wait_for_folder_store(&mut app);
        app.select_single(0);
        draw(&mut app);
        app.leave_results();
        wait_for_folder_store(&mut app);
        draw(&mut app);
        assert_eq!(draw(&mut app), before);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_rating_not_yet_written_shows() {
        let mut two = Two::new("results-queued");
        let a = two.a[1].clone();
        two.app.select_single(1);
        two.app.handle_key(KeyCode::Digit3);
        two.search(&[&a]);
        assert_eq!(two.app.ratings.get(&a), Some(&3));
        assert_eq!(two.app.folder_store.get(&a), Some(3));
        two.flush();
        assert_eq!(rating(&a), Some(3));
    }

    #[test]
    fn no_mark_is_taken_before_the_sidecars_are_read() {
        let mut two = Two::new("results-loading");
        save_rating(&two.b[0], 2);
        let b = two.b[0].clone();
        two.land(&[&b]);
        two.app.select_single(0);
        two.app.handle_key(KeyCode::Digit5);
        wait_for_folder_store(&mut two.app);
        two.flush();
        assert_eq!(rating(&b), Some(2));
        assert_eq!(two.app.ratings.get(&b), Some(&2));
    }

    #[test]
    fn leaving_puts_the_folder_back_as_it_was() {
        let mut two = Two::new("results-leave");
        two.app.select_single(1);
        let (a, b) = (two.a[1].clone(), two.b[0].clone());
        two.search(&[&b]);
        assert!(two.app.on_results());
        two.app.handle_key(KeyCode::Escape);
        wait_for_folder_store(&mut two.app);
        assert_eq!(two.app.open_dir(), a.parent());
        assert_eq!(two.app.selected_path(), Some(a));
        assert_eq!(two.app.search_text(), None);
        assert!(!two.app.read_only());
    }

    #[test]
    fn leaving_goes_home_when_the_folder_is_gone_from_the_catalog() {
        let mut two = Two::new("results-home");
        let b = two.b[0].clone();
        two.search(&[&b]);
        let root = two.root.clone();
        assert!(two.app.catalog.remove_folder(&root));
        std::fs::remove_dir_all(&root).unwrap();
        two.app.clear_search();
        assert!(two.app.playlist.is_none());
        assert!(two.app.results.is_none());
        assert_eq!(two.app.search_text(), None);
    }

    #[test]
    fn go_to_folder_opens_it_with_the_photo_selected() {
        let mut two = Two::new("results-go");
        let (a, b) = (two.a[0].clone(), two.b[1].clone());
        two.search(&[&a, &b]);
        two.app.select_single(1);
        two.app.go_to_folder();
        wait_for_folder_store(&mut two.app);
        assert_eq!(two.app.open_dir(), b.parent());
        assert_eq!(two.app.selected_path(), Some(b));
        assert_eq!(visible_names(&two.app), ["0.jpg", "1.jpg"]);
        assert!(!two.app.read_only());
    }

    #[test]
    fn the_page_sorts_best_first_or_by_name_and_leaves_the_folders_sort() {
        let mut two = Two::new("results-sort");
        let before = two.app.sort_order();
        let (a0, a1, b0) = (two.a[0].clone(), two.a[1].clone(), two.b[0].clone());
        two.search(&[&a1, &b0, &a0]);
        assert_eq!(visible_names(&two.app), ["1.jpg", "0.jpg", "0.jpg"]);
        two.app.set_sort(GridSort::Name);
        assert_eq!(visible_names(&two.app), ["0.jpg", "0.jpg", "1.jpg"]);
        two.app.leave_results();
        assert_eq!(two.app.sort_order(), before);
    }

    #[test]
    fn an_agent_sees_and_does_nothing_on_the_page() {
        let mut two = Two::new("results-agent");
        let a = two.a[0].clone();
        two.app.set_anchor(a.parent().unwrap(), true);
        assert_eq!(two.app.screenshot_shows_outside(), None);
        two.search(&[&a]);
        two.app.select_single(0);
        assert!(two.app.screenshot_shows_outside().is_some());
        let list = serde_json::to_value(two.app.agent_list()).unwrap();
        assert_eq!(list["photos"], serde_json::json!([]));
        let state = serde_json::to_value(two.app.agent_state()).unwrap();
        assert_eq!(state["photo"], serde_json::Value::Null);
        assert!(!state.to_string().contains("a cat"), "{state}");
        assert_eq!(state["visible"], 0);
        assert!(two.app.run_from_agent(rate(5)).is_err());
        two.flush();
        assert_eq!(rating(&a), None);
    }
}
