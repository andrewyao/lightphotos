//! The one dispatcher for [`Command`]: the keyboard, the menu bar and
//! `--drive` all run commands through [`App::run`].

use super::*;

use crate::command::{
    self, Blocker, Command, CommandError, FilterParams, FlagChange, FlagShown, Outcome, Photos,
    SelectWord, Selection, SortKey, SortParams, StarCmp, Step, View, Zoom,
};
use crate::sidecar::{ColorLabel, Flag};

impl App {
    /// Runs `cmd` if [`check`](Self::check) allows it.
    pub(crate) fn run(&mut self, cmd: Command) -> Result<Outcome, CommandError> {
        self.check(&cmd)?;
        if matches!(cmd, Command::Undo | Command::Redo) {
            let out = self.apply_command(cmd);
            self.request_redraw();
            return out;
        }
        // Every develop write of one command is one undo step.
        self.history.begin();
        let out = self.apply_command(cmd);
        self.history.end();
        self.save_edit_unless_dragging();
        self.request_redraw();
        // A search's photo finds out only now that its folder is held.
        if self.on_results() {
            if let Some(reason) = self.revert_refused_edits() {
                return Err(CommandError::Failed { reason });
            }
        }
        out
    }

    /// For the keyboard and the menu. An error that only means there was
    /// nothing to act on does nothing, as a dead key always has. Any other
    /// shows in the status toast.
    pub(crate) fn run_ui(&mut self, cmd: Command) {
        if let Err(e) = self.run(cmd) {
            if !e.is_nothing_to_do() {
                self.set_status(StatusKind::Error, e.to_string());
            }
        }
    }

    /// Whether `cmd` can run now: nothing holds the input, its params are in
    /// range, and it has photos to act on.
    pub(crate) fn check(&self, cmd: &Command) -> Result<(), CommandError> {
        if let Some(by) = self.blocker(cmd) {
            return Err(CommandError::Busy { by });
        }
        // Before anything runs, so an undo neither stops a batch nor pops
        // its step in a folder that can't save the result.
        if cmd.writes_photos() {
            let refused = match cmd.only_marks() {
                true if self.on_results() => self.mark_refused_text(),
                _ => self.job_refused_text(),
            };
            if let Some(reason) = refused {
                return Err(CommandError::Failed { reason });
            }
            // A folder still deciding its visit can't take an edit yet: the
            // store drops the write, but `run` would still report success and
            // leave a stale undo step. The keyboard gate refuses here too
            // (`refuse_edit`). Auto Tone and scoring are jobs that defer
            // across the opening instead (docs/design/folder-lock.md row 47).
            if self.folder_store.opening()
                && !matches!(cmd, Command::AutoTone(_) | Command::Score(_))
            {
                return Err(CommandError::Failed {
                    reason: crate::i18n::t().folder_opening.to_string(),
                });
            }
        }
        let loupe = self.mode == ViewMode::Loupe;
        match cmd {
            Command::Zoom(_) if !loupe => {
                return Err(CommandError::NeedsView { view: View::Loupe });
            }
            Command::Filter(_) | Command::Sort(_) if loupe => {
                return Err(CommandError::NeedsView { view: View::Grid });
            }
            Command::Filter(p) => p.validate()?,
            Command::SavePreset(_) if !loupe => {
                return Err(CommandError::NeedsView { view: View::Loupe });
            }
            Command::SavePreset(p) => p.validate()?,
            Command::PasteSettings(_) if !self.has_copied_settings() => {
                return Err(CommandError::Failed {
                    reason: "nothing is copied; run settings.copy first".into(),
                });
            }
            Command::Rotate(p) if p.photos.is_selected() && !loupe => {
                return Err(CommandError::NeedsView { view: View::Loupe });
            }
            Command::View(p) if p.mode != View::Grid && self.selected_path().is_none() => {
                return Err(CommandError::NoPhotos);
            }
            Command::Navigate(_) if self.visible.is_empty() => return Err(CommandError::NoPhotos),
            Command::Develop(p) => p.validate()?,
            Command::Crop(p) => p.validate()?,
            _ => {}
        }
        match cmd.photos() {
            // The menu bar checks every item on each event-loop turn, so this
            // counts the selection rather than building its path list.
            // `apply_command` resolves the paths when the command runs.
            Some(Photos::Selected) => {
                if self.action_count() == 0 && self.selected_path().is_none() {
                    return Err(CommandError::NoPhotos);
                }
            }
            Some(photos) => {
                self.resolve(photos)?;
            }
            None => {}
        }
        Ok(())
    }

    /// The modal that holds the input, in `handle_key`'s order. Rotate still
    /// works while cropping, as Cmd+[ does.
    fn blocker(&self, cmd: &Command) -> Option<Blocker> {
        self.input_blocker().filter(|&by| {
            !(by == Blocker::Crop && matches!(cmd, Command::Rotate(p) if p.photos.is_selected()))
        })
    }

    /// The modal that holds the keyboard, if any.
    pub(crate) fn input_blocker(&self) -> Option<Blocker> {
        Some(if self.tour_step().is_some() {
            Blocker::Tour
        } else if self.confirm_open() {
            Blocker::Confirm
        } else if self.copy_dialog.is_some() {
            Blocker::CopySettings
        } else if self.straighten_tool() != StraightenTool::Off {
            Blocker::Straighten
        } else if self.cropping() {
            Blocker::Crop
        } else if self.tool == LoupeTool::WbPicker {
            Blocker::WbPicker
        } else if self.tool == LoupeTool::TouchUp {
            Blocker::TouchUp
        } else if self.preset_name_edit.is_some() {
            Blocker::PresetName
        } else if self.import_dialog_open() {
            Blocker::GeotagImport
        } else if self.search_question_open() {
            Blocker::SearchQuestion
        } else if self.show_settings {
            Blocker::Settings
        } else {
            return None;
        })
    }

    /// The photos `photos` names. `Selected` is what the keyboard acts on.
    /// A name is an absolute path or a file name in the open folder. A photo
    /// named twice is acted on once, as headless mode does.
    pub(crate) fn resolve(&self, photos: &Photos) -> Result<Vec<PathBuf>, CommandError> {
        let paths: Vec<PathBuf> = match photos {
            Photos::Selected => {
                let paths = self.action_paths();
                if paths.is_empty() {
                    self.selected_path().into_iter().collect()
                } else {
                    paths
                }
            }
            Photos::Named(names) => {
                let mut seen = std::collections::HashSet::new();
                let mut paths = Vec::new();
                for name in names {
                    let path = self.resolve_one(name)?;
                    if seen.insert(path.clone()) {
                        paths.push(path);
                    }
                }
                paths
            }
        };
        if paths.is_empty() {
            return Err(CommandError::NoPhotos);
        }
        Ok(paths)
    }

    /// In a folder a file name names at most one photo. On a search's page it
    /// names the best match of that name, and a full path names any.
    fn resolve_one(&self, name: &Path) -> Result<PathBuf, CommandError> {
        let entries = self.playlist.as_ref().map_or(&[][..], |pl| pl.entries());
        entries
            .iter()
            .find(|e| {
                if name.is_absolute() {
                    e.as_path() == name
                } else {
                    e.file_name() == Some(name.as_os_str())
                }
            })
            .cloned()
            .ok_or_else(|| CommandError::NoSuchPhoto {
                name: name.display().to_string(),
            })
    }

    fn apply_command(&mut self, cmd: Command) -> Result<Outcome, CommandError> {
        let done = |photos: usize| {
            Ok(Outcome {
                photos,
                pending: false,
            })
        };
        match cmd {
            Command::OpenFolder(p) => {
                self.open_folder_at(p.path)?;
                done(0)
            }
            Command::NewCatalog(p) => {
                self.create_catalog_at(&p.path)
                    .map_err(|reason| CommandError::Failed { reason })?;
                done(0)
            }
            Command::OpenCatalog(p) => {
                self.open_catalog_at(&p.path)
                    .map_err(|reason| CommandError::Failed { reason })?;
                done(0)
            }
            Command::SwitchCatalog(p) => {
                self.switch_catalog_named(&p.name)
                    .map_err(|reason| CommandError::Failed { reason })?;
                done(0)
            }
            Command::View(p) => {
                match p.mode {
                    View::Grid => self.enter_grid(),
                    View::Loupe => self.enter_loupe(),
                    View::Develop => self.open_develop(),
                }
                done(0)
            }
            Command::Zoom(p) => {
                match p.zoom {
                    Zoom::Fit => self.fit_to_window(),
                    Zoom::Actual => self.reset_100(),
                    Zoom::In => self.zoom_by(ZOOM_STEP),
                    Zoom::Out => self.zoom_by(1.0 / ZOOM_STEP),
                    Zoom::Cycle => self.cycle_zoom(),
                }
                done(0)
            }
            Command::Filter(p) => {
                if matches!(p.search, Some(Some(_))) {
                    self.needs_search()?;
                }
                self.filter_grid(p);
                Ok(Outcome {
                    photos: self.visible_len(),
                    pending: self.searching(),
                })
            }
            Command::Sort(p) => {
                self.sort_grid(p)?;
                done(self.visible_len())
            }
            Command::Select(p) => self.select_photos(&p.photos),
            Command::Navigate(p) => {
                self.navigate(p.to);
                done(1)
            }
            Command::Rate(p) => {
                let paths = self.resolve(&p.photos)?;
                if p.photos.is_selected() {
                    self.rate_key(p.stars.get(), p.advance);
                } else {
                    for path in &paths {
                        self.set_rating_of(path.clone(), p.stars.get());
                    }
                }
                done(paths.len())
            }
            Command::Flag(p) => {
                let paths = self.resolve(&p.photos)?;
                let flag = match p.flag {
                    FlagChange::Pick => Some(Flag::Pick),
                    FlagChange::Reject => Some(Flag::Reject),
                    FlagChange::None => None,
                    FlagChange::TogglePick => {
                        let all = paths.iter().all(|p| self.flag_of(p) == Some(Flag::Pick));
                        (!all).then_some(Flag::Pick)
                    }
                };
                match p.photos {
                    Photos::Selected if p.flag == FlagChange::TogglePick => self.toggle_pick(),
                    Photos::Selected => self.set_flag(flag),
                    Photos::Named(_) => {
                        for path in &paths {
                            self.put_flag(path, flag);
                        }
                        self.after_flag_change();
                    }
                }
                done(paths.len())
            }
            Command::Label(p) => {
                let paths = self.resolve(&p.photos)?;
                self.set_label_of(&paths, p.label, p.on);
                done(paths.len())
            }
            Command::Rotate(p) => {
                if p.photos.is_selected() {
                    self.rotate(p.clockwise);
                    return done(1);
                }
                let paths = self.resolve(&p.photos)?;
                for path in &paths {
                    self.rotate_path(path, p.clockwise);
                }
                done(paths.len())
            }
            Command::Develop(p) => {
                let paths = self.resolve(&p.photos)?;
                done(self.edit_each(&paths, |adj| p.apply(adj)))
            }
            Command::Reset(p) => {
                let paths = self.resolve(&p.photos)?;
                done(self.edit_each(&paths, command::reset))
            }
            Command::Crop(p) => {
                let paths = self.resolve(&p.photos)?;
                // Every photo's edit is checked before any is written.
                let edits = paths
                    .iter()
                    .map(|path| {
                        let adj = self.edits.get(path).copied().unwrap_or_default();
                        p.apply(adj, || self.photo_size(path))
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                for (path, adj) in paths.iter().zip(edits) {
                    self.edit_each(std::slice::from_ref(path), |_| adj);
                }
                let n = paths.len();
                if self.fitted
                    && self
                        .shown
                        .path()
                        .is_some_and(|s| paths.iter().any(|p| p == s))
                {
                    self.fit_to_window();
                }
                done(n)
            }
            Command::AddMask(_) | Command::SetMask(_) | Command::ClearMasks(_) => {
                let photos = cmd.photos().cloned().unwrap_or_default();
                let paths = self.resolve(&photos)?;
                let edits = paths
                    .iter()
                    .map(|path| {
                        let masks = self.masks.get(path).map(Vec::as_slice).unwrap_or(&[]);
                        cmd.edit_masks(masks).unwrap_or_else(|| Ok(masks.to_vec()))
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                for (path, masks) in paths.iter().zip(edits) {
                    self.put_masks(path, masks);
                }
                let shown = self
                    .shown
                    .path()
                    .is_some_and(|s| paths.iter().any(|p| p == s));
                if shown && matches!(cmd, Command::AddMask(_)) {
                    self.mask_selected = self.current_masks().len().checked_sub(1);
                }
                done(paths.len())
            }
            Command::Monochrome(p) => {
                let paths = self.resolve(&p.photos)?;
                let on = p.on.unwrap_or_else(|| {
                    !paths
                        .iter()
                        .all(|p| self.edits.get(p).is_some_and(Adjustments::is_monochrome))
                });
                let saturation = if on { -100.0 } else { 0.0 };
                done(self.edit_each(&paths, |adj| Adjustments { saturation, ..adj }))
            }
            Command::AutoTone(p) => {
                let paths = self.resolve(&p.photos)?;
                if p.photos.is_selected() {
                    self.auto_tone_selected();
                } else {
                    self.auto_tone_batch(paths.clone(), autotone::DeferredAutoToneMode::Append);
                }
                Ok(Outcome {
                    photos: paths.len(),
                    pending: self.autotone.is_running() || self.folder_store_loading(),
                })
            }
            Command::Score(p) => {
                let paths = self.resolve(&p.photos)?;
                if !self.scoring_available() {
                    return Err(CommandError::Failed {
                        reason: "scoring runs only in the macOS app, which has Apple's Vision \
                                 framework"
                            .into(),
                    });
                }
                if p.photos.is_selected() {
                    self.score_selection();
                } else {
                    self.score_paths(paths.clone());
                }
                Ok(Outcome {
                    photos: paths.len(),
                    pending: self.score_job.is_some(),
                })
            }
            Command::Index(p) => {
                let paths = self.resolve(&p.photos)?;
                self.needs_search()?;
                self.index_photos_from_command(&p.photos, paths.clone())?;
                self.search_model_here()?;
                Ok(Outcome {
                    photos: paths.len(),
                    pending: self.index_progress().is_some()
                        || self.search_model_progress().is_some(),
                })
            }
            Command::CopySettings(p) => {
                let items = p.items()?;
                let path = match &self.action_paths()[..] {
                    [] => return Err(CommandError::NoPhotos),
                    [one] => one.clone(),
                    many => {
                        return Err(CommandError::Failed {
                            reason: format!(
                                "settings.copy copies one photo's settings and {} are \
                                 selected; select one",
                                many.len()
                            ),
                        })
                    }
                };
                let items = items.unwrap_or_else(|| self.remembered_copy_items());
                self.copy_from(path, items);
                done(1)
            }
            Command::PasteSettings(p) => {
                let paths = self.resolve(&p.photos)?;
                let n = paths.len();
                self.paste_settings_onto(paths);
                done(n)
            }
            Command::Preset(p) => {
                let paths = self.resolve(&p.photos)?;
                let failed = |reason| CommandError::Failed { reason };
                let preset = self
                    .find_preset(&p.name, p.group.as_deref())
                    .map_err(failed)?;
                let (_, look) = self
                    .resolve_preset(&preset)
                    .ok_or_else(|| failed(format!("preset `{}` is gone", p.name)))?;
                let n = self.apply_look_to(&look, crate::develop::copy::CopyItems::LOOK, &paths);
                done(n)
            }
            Command::SavePreset(p) => {
                if self.shown.path().is_none() {
                    return Err(CommandError::NoPhotos);
                }
                // The prompt suffixes a taken name, but a caller that
                // applies by name would then reach the older preset.
                if self.presets.has_name(&p.name) {
                    return Err(CommandError::Failed {
                        reason: format!(
                            "a preset named `{}` exists; pick another name",
                            p.name.trim()
                        ),
                    });
                }
                if self.save_preset_from_shown(&p.name).is_none() {
                    let reason = self
                        .presets
                        .take_error()
                        .unwrap_or_else(|| "the preset library has no room left".into());
                    self.set_status(StatusKind::Error, reason.clone());
                    return Err(CommandError::Failed { reason });
                }
                done(1)
            }
            Command::AddPresetFolder(p) => {
                self.add_preset_folder(&p.path)
                    .map_err(|reason| CommandError::Failed { reason })?;
                done(0)
            }
            Command::Export(p) => {
                let paths = self.resolve(&p.photos)?;
                let pending = self
                    .export_with(paths.clone(), p.settings, None)
                    .map_err(|why| CommandError::Failed { reason: why })?;
                Ok(Outcome {
                    photos: paths.len(),
                    pending,
                })
            }
            #[cfg(not(target_arch = "wasm32"))]
            Command::ImportGpsTracks(p) => {
                self.start_geotag(&p.paths, p.camera_minus_utc_s)?;
                Ok(Outcome {
                    photos: 0,
                    pending: true,
                })
            }
            #[cfg(not(target_arch = "wasm32"))]
            Command::ClearGeotags => {
                self.clear_geotags()
                    .map_err(|reason| CommandError::Failed { reason })?;
                Ok(Outcome {
                    photos: 0,
                    pending: true,
                })
            }
            #[cfg(target_arch = "wasm32")]
            Command::ImportGpsTracks(_) | Command::ClearGeotags => Err(CommandError::Failed {
                reason: "GPS track import runs only in the desktop app".into(),
            }),
            Command::Undo => done(self.undo_edit()),
            Command::Redo => done(self.redo_edit()),
        }
    }

    /// `path`'s size in display pixels, which a straightened crop needs.
    /// Read from the file when the app has not loaded it yet.
    fn photo_size(&self, path: &Path) -> Result<(f32, f32), CommandError> {
        let from_meta = |m: &image_decode::ImageMetadata| m.source_size;
        let size = match self.exif_cache.get(path).and_then(from_meta) {
            Some((w, h)) => Some((w as f32, h as f32)),
            None if self.shown.path() == Some(path) => Some(self.image_size()),
            None => {
                from_meta(&image_decode::read_metadata(path)).map(|(w, h)| (w as f32, h as f32))
            }
        };
        size.filter(|&(w, h)| w > 0.0 && h > 0.0)
            .ok_or_else(|| CommandError::Failed {
                reason: format!(
                    "cannot read the size of {}, which a straightened crop needs",
                    path.display()
                ),
            })
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn open_folder_at(&mut self, path: PathBuf) -> Result<(), CommandError> {
        if !path.is_dir() {
            return Err(CommandError::Failed {
                reason: format!("{} is not a folder", path.display()),
            });
        }
        self.finish_folder_jobs();
        self.load_folder(path);
        Ok(())
    }

    #[cfg(target_arch = "wasm32")]
    fn open_folder_at(&mut self, _path: PathBuf) -> Result<(), CommandError> {
        Err(CommandError::Failed {
            reason: "the browser opens folders only through its folder picker".into(),
        })
    }

    fn select_photos(&mut self, photos: &Selection) -> Result<Outcome, CommandError> {
        match photos {
            Selection::Word(SelectWord::All) => self.select_all(),
            Selection::Word(SelectWord::None) => self.deselect_all(),
            Selection::Named(names) => {
                let paths = self.resolve(&Photos::Named(names.clone()))?;
                let mut cells = BTreeSet::new();
                for path in &paths {
                    let cell = self
                        .playlist
                        .as_ref()
                        .and_then(|pl| pl.entries().iter().position(|e| e == path))
                        .and_then(|idx| self.place_of(idx).cell())
                        .ok_or_else(|| CommandError::Failed {
                            reason: format!(
                                "{} is not shown: a filter or a closed stack hides it",
                                path.display()
                            ),
                        })?;
                    cells.insert(cell);
                }
                self.sel = cells.iter().next().copied();
                self.anchor = self.sel;
                self.selected = cells;
                if self.mode == ViewMode::Loupe {
                    self.load_selected();
                    self.request_neighbors();
                }
            }
        }
        Ok(Outcome {
            photos: self.selection_count(),
            pending: false,
        })
    }

    fn needs_search(&self) -> Result<(), CommandError> {
        match self.no_search_reason() {
            Some(reason) => Err(CommandError::Failed {
                reason: reason.into(),
            }),
            None => Ok(()),
        }
    }

    /// An error while the download question is up: the indexing run just
    /// asked for waits on a person, and may never start.
    fn search_model_here(&self) -> Result<(), CommandError> {
        if self.search_question_open() {
            return Err(CommandError::Failed {
                reason: "the search model is not downloaded; it runs once a person says yes \
                         to the download question on screen"
                    .into(),
            });
        }
        Ok(())
    }

    /// Sets each filter `p` names. A star filter the toolbar shows as
    /// "unrated" (= 0, <= 0) becomes its `= 0`, and `>= 0` shows every photo,
    /// so the toolbar can always show the filter that is on.
    fn filter_grid(&mut self, p: FilterParams) {
        if let Some(rating) = p.rating {
            let filter = rating.and_then(|r| {
                let cmp = match r.cmp {
                    StarCmp::AtLeast => Cmp::Gte,
                    StarCmp::Exactly => Cmp::Eq,
                    StarCmp::AtMost => Cmp::Lte,
                };
                match (cmp, r.stars.get()) {
                    (Cmp::Gte, 0) => None,
                    (_, 0) => Some((Cmp::Eq, 0)),
                    (cmp, n) => {
                        self.filter_cmp = cmp;
                        Some((cmp, n))
                    }
                }
            });
            self.set_filter(filter);
        }
        if let Some(flag) = p.flag {
            self.set_flag_filter(match flag {
                FlagShown::All => FlagSet::ALL,
                FlagShown::Picked => FlagSet::only(Some(Flag::Pick)),
                FlagShown::Unflagged => FlagSet::only(None),
                FlagShown::Rejected => FlagSet::only(Some(Flag::Reject)),
            });
        }
        if let Some(labels) = p.labels {
            let mut shown = Vec::new();
            for label in labels {
                if !shown.contains(&label) {
                    shown.push(label);
                }
            }
            self.set_label_filter(shown);
        }
        match p.search {
            Some(Some(text)) => self.run_search(&text),
            Some(None) => self.clear_search(),
            None => {}
        }
    }

    /// Sorts the Grid by `p.by`, in its natural direction unless `p.reverse`.
    fn sort_grid(&mut self, p: SortParams) -> Result<(), CommandError> {
        if self.search_ranks().is_some() {
            return Err(CommandError::Failed {
                reason: "a search shows its best match first; end it with view.filter \
                         {\"search\": null} to sort"
                    .into(),
            });
        }
        let key = match p.by {
            SortKey::Name => GridSort::Name,
            SortKey::Time => GridSort::Time,
            SortKey::Modified => GridSort::Modified,
            SortKey::Size => GridSort::Size,
            SortKey::Shutter => GridSort::Shutter,
            SortKey::Quality => GridSort::Quality,
            SortKey::Rating => GridSort::Rating,
            SortKey::Edited => GridSort::Edited,
        };
        if key == GridSort::Quality && !self.quality_sort_available() {
            let reason = if self.scoring_available() {
                "a scoring run is going, and each new score would reorder the Grid; sort by \
                 quality once get_state no longer shows `scoring`"
            } else {
                "sorting by quality needs scores, which only the macOS app makes"
            };
            return Err(CommandError::Failed {
                reason: reason.into(),
            });
        }
        let mut order = SortOrder::by(key);
        order.descending ^= p.reverse;
        self.apply_sort(order);
        Ok(())
    }

    fn navigate(&mut self, to: Step) {
        let last = self.visible.len().saturating_sub(1);
        match (to, self.mode) {
            (Step::Next, ViewMode::Loupe) => self.step_loupe(true),
            (Step::Previous, ViewMode::Loupe) => self.step_loupe(false),
            (Step::Next, ViewMode::Grid) => self.move_grid(1, 0),
            (Step::Previous, ViewMode::Grid) => self.move_grid(-1, 0),
            (Step::First | Step::Last, mode) => {
                self.select_single(if to == Step::First { 0 } else { last });
                if mode == ViewMode::Loupe {
                    self.load_selected();
                    self.request_neighbors();
                }
            }
        }
    }

    /// Sets `label` on each path, or clears it where it is set. `on: None`
    /// toggles: on, or off when every path has it already.
    pub(super) fn set_label_of(&mut self, paths: &[PathBuf], label: ColorLabel, on: Option<bool>) {
        let on = on.unwrap_or_else(|| {
            !paths
                .iter()
                .all(|p| self.folder_store.label(p) == Some(label))
        });
        for path in paths {
            if on {
                self.put_label(path, Some(label));
            } else if self.folder_store.label(path) == Some(label) {
                self.put_label(path, None);
            }
        }
        if !self.label_filter.is_empty() {
            self.refilter_after_folder_store_change();
            self.resync_loupe_selection();
        }
        self.history.seal();
        self.request_redraw();
    }

    /// The one writer of a photo's label for an edit: records the label it
    /// replaces for Undo, then stores the new one.
    fn put_label(&mut self, path: &Path, label: Option<ColorLabel>) {
        if !self.folder_store.takes_mark(path) {
            return;
        }
        let before = self.folder_store.label(path);
        if before != label {
            self.history.note_label(path, before);
        }
        self.folder_store.set_label(path, label);
    }

    fn rotate_path(&mut self, path: &Path, cw: bool) {
        if self.shown.path() == Some(path) && self.mode == ViewMode::Loupe {
            self.rotate(cw);
            return;
        }
        let now = self.rotations.get(path).copied().unwrap_or(0);
        self.history.note_rotation(path, now);
        self.store_rotation(path, (now % 4 + if cw { 1 } else { 3 }) % 4);
        self.history.seal();
    }

    /// Stores `step` quarter turns as `path`'s rotation in the mirror and the
    /// folder store. No undo record.
    pub(super) fn store_rotation(&mut self, path: &Path, step: u8) {
        if step == 0 {
            self.rotations.remove(path);
        } else {
            self.rotations.insert(path.to_path_buf(), step);
        }
        self.folder_store.set_rotation(path, step);
    }
}

/// A zoom in or out step, as Cmd+= and Cmd+- take.
const ZOOM_STEP: f32 = 1.2;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::{folder_app, visible_names};
    use crate::command::{CropParams, DevelopParams, FlagParams, LabelParams, RateParams, Stars};
    use crate::develop::{Crop, SliderId, Straighten};

    fn run(app: &mut App, json: &str) -> Result<Outcome, CommandError> {
        app.run(Command::parse(json)?)
    }

    /// The test photos are empty files, so give them a size to straighten.
    fn sized(app: &mut App, paths: &[PathBuf], size: (u32, u32)) {
        for path in paths {
            let meta = image_decode::ImageMetadata {
                source_size: Some(size),
                ..Default::default()
            };
            app.exif_cache.insert(path.clone(), meta);
        }
    }

    /// Headless mode edits a sidecar through the lib. It must leave the same
    /// sidecar the app leaves for the same command on the same photo.
    #[test]
    fn develop_set_on_a_record_matches_the_app() {
        use crate::sidecar::{self, ImageRecord};
        let (mut app, dir, paths) = folder_app("cmd-headless-parity", 2);
        let mut start = ImageRecord {
            rating: Some(3),
            ..ImageRecord::default()
        };
        start.edit(1_700_000_000, |r| {
            r.adjustments.exposure = 0.5;
            r.adjustments.contrast = 10.0;
        });
        sidecar::write_record(&paths[0], &start).unwrap();
        crate::app::test_support::load_folder(&mut app, &dir);

        let json = r#"{"id":"develop.set","params":{"photos":["0.jpg"],
            "controls":{"exposure":{"by":0.3},"contrast":"default","highlights":-20}}}"#;
        let cmd = Command::parse(json).unwrap();
        let mut headless = start.clone();
        command::apply_to_records(&cmd, std::slice::from_mut(&mut headless), |_| {
            Ok((4000.0, 3000.0))
        })
        .unwrap();
        assert_eq!(app.run(cmd).map(|o| o.photos), Ok(1));
        app.folder_store
            .flush_blocking(std::time::Duration::from_secs(10));

        let saved = sidecar::read_record(&paths[0]).unwrap();
        assert_ne!(saved.adjustments, start.adjustments, "the app edited it");
        assert!(saved.edited.is_some() && headless.edited.is_some());
        assert_eq!(
            ImageRecord {
                edited: None,
                ..saved
            },
            ImageRecord {
                edited: None,
                ..headless
            }
        );
    }

    /// A toggle on several photos is one decision for the set, in the app
    /// and headless alike: a mixed set turns on, a uniform one turns off.
    #[test]
    fn toggles_on_a_mixed_set_match_the_app() {
        use crate::sidecar::{self, ColorLabel, Flag, ImageRecord};
        let mut mono = ImageRecord::default();
        mono.edit(1_700_000_000, |r| r.adjustments.saturation = -100.0);
        let mixed = [
            ImageRecord {
                flag: Some(Flag::Pick),
                label: Some(ColorLabel::Red),
                ..mono
            },
            ImageRecord::default(),
        ];
        type Field = fn(&ImageRecord) -> String;
        let cases: [(&str, Field); 3] = [
            (
                r#"{"id":"photo.flag","params":{"flag":"toggle_pick","photos":["0.jpg","1.jpg"]}}"#,
                |r| format!("{:?}", r.flag),
            ),
            (
                r#"{"id":"photo.label","params":{"label":"red","photos":["0.jpg","1.jpg"]}}"#,
                |r| format!("{:?}", r.label),
            ),
            (
                r#"{"id":"develop.monochrome","params":{"photos":["0.jpg","1.jpg"]}}"#,
                |r| r.adjustments.is_monochrome().to_string(),
            ),
        ];
        for (json, field) in cases {
            let (mut app, dir, paths) = folder_app("cmd-toggle-parity", 2);
            for (path, rec) in paths.iter().zip(&mixed) {
                sidecar::write_record(path, rec).unwrap();
            }
            crate::app::test_support::load_folder(&mut app, &dir);

            let cmd = Command::parse(json).unwrap();
            let mut headless = mixed.clone();
            command::apply_to_records(&cmd, &mut headless, |_| Ok((4000.0, 3000.0))).unwrap();
            assert_eq!(app.run(cmd).map(|o| o.photos), Ok(2), "{json}");
            app.folder_store
                .flush_blocking(std::time::Duration::from_secs(10));

            let saved: Vec<String> = paths
                .iter()
                .map(|p| field(&sidecar::read_record(p).unwrap()))
                .collect();
            let settled: Vec<String> = headless.iter().map(field).collect();
            assert_eq!(saved, settled, "{json}");
            assert_eq!(saved[0], saved[1], "one value for the set: {json}");
        }
    }

    /// A sidecar comes from whoever supplied the folder, and its rotation is
    /// any u8. Turning such a photo wraps instead of overflowing.
    #[test]
    fn rotating_a_photo_with_a_hostile_saved_rotation_wraps() {
        let (mut app, dir, paths) = folder_app("cmd-rotate-hostile", 1);
        let side = dir.join(crate::sidecar::SIDECAR_DIR);
        std::fs::create_dir_all(&side).unwrap();
        std::fs::write(side.join("0.jpg.xmp"), r#"{"rotation":255}"#).unwrap();
        crate::app::test_support::load_folder(&mut app, &dir);

        let cw = r#"{"id":"photo.rotate","params":{"clockwise":true,"photos":["0.jpg"]}}"#;
        assert_eq!(run(&mut app, cw).map(|o| o.photos), Ok(1));
        assert_eq!(
            app.folder_store.rotation(&paths[0]),
            0,
            "3 and a quarter turn"
        );
    }

    /// Headless dedupes the photos a command names; the app must too, or
    /// the same command turns a photo twice in one and once in the other.
    #[test]
    fn a_photo_named_twice_is_acted_on_once() {
        let (mut app, dir, paths) = folder_app("cmd-rotate-twice", 2);
        crate::app::test_support::load_folder(&mut app, &dir);
        let both = format!("{:?}", paths[1].display().to_string());
        let cw = format!(
            r#"{{"id":"photo.rotate","params":{{"clockwise":true,
                "photos":["1.jpg","0.jpg","1.jpg",{both}]}}}}"#
        );
        assert_eq!(run(&mut app, &cw).map(|o| o.photos), Ok(2));
        assert_eq!(app.folder_store.rotation(&paths[0]), 1);
        assert_eq!(
            app.folder_store.rotation(&paths[1]),
            1,
            "a quarter turn, not three"
        );
        let named = Photos::Named(vec!["1.jpg".into(), "0.jpg".into(), "1.jpg".into()]);
        assert_eq!(
            app.resolve(&named),
            Ok(vec![paths[1].clone(), paths[0].clone()])
        );
    }

    #[test]
    fn a_crop_set_that_fails_one_photo_writes_none() {
        let (mut app, _, paths) = folder_app("cmd-crop-atomic", 2);
        sized(&mut app, &paths[..1], (4000, 3000));
        app.select_all();
        let err = run(&mut app, r#"{"id":"crop.set","params":{"straighten":4}}"#).unwrap_err();
        assert!(
            matches!(&err, CommandError::Failed { reason } if reason.contains("1.jpg")),
            "{err}"
        );
        for path in &paths {
            assert!(
                app.folder_store.adjustments(path).is_identity(),
                "{}",
                path.display()
            );
        }

        sized(&mut app, &paths, (3000, 4000));
        let err = run(
            &mut app,
            r#"{"id":"crop.set","params":{"straighten":4,"crop":{"left":0,"top":0,"right":1,"bottom":0.98}}}"#,
        )
        .unwrap_err();
        assert!(
            matches!(&err, CommandError::BadParams { reason, .. } if reason.contains("4° straighten")),
            "{err}"
        );
        for path in &paths {
            assert!(
                app.folder_store.adjustments(path).is_identity(),
                "{}",
                path.display()
            );
        }
    }

    fn named(paths: &[PathBuf]) -> Photos {
        Photos::Named(
            paths
                .iter()
                .map(|p| PathBuf::from(p.file_name().unwrap()))
                .collect(),
        )
    }

    #[test]
    fn rate_acts_on_the_selection_or_on_named_photos() {
        let (mut app, _, paths) = folder_app("cmd-rate", 3);
        app.select_single(1);
        assert_eq!(
            run(&mut app, r#"{"id":"photo.rate","params":{"stars":4}}"#),
            Ok(Outcome {
                photos: 1,
                pending: false
            })
        );
        assert_eq!((app.rating_of(&paths[0]), app.rating_of(&paths[1])), (0, 4));

        let cmd = Command::Rate(RateParams {
            stars: Stars::try_from(2).unwrap(),
            advance: false,
            photos: Photos::Named(vec!["0.jpg".into(), paths[2].clone()]),
        });
        assert_eq!(
            app.run(cmd).map(|o| o.photos),
            Ok(2),
            "a bare name and a path"
        );
        let ratings: Vec<u8> = paths.iter().map(|p| app.rating_of(p)).collect();
        assert_eq!(ratings, [2, 4, 2]);
    }

    #[test]
    fn flag_and_label_act_like_their_keys() {
        let (mut app, _, paths) = folder_app("cmd-flag", 2);
        app.set_flag_filter(crate::navigation::FlagSet::ALL);
        app.select_single(0);
        run(
            &mut app,
            r#"{"id":"photo.flag","params":{"flag":"reject"}}"#,
        )
        .unwrap();
        assert_eq!(app.flag_of(&paths[0]), Some(Flag::Reject));
        run(
            &mut app,
            r#"{"id":"photo.flag","params":{"flag":"toggle_pick"}}"#,
        )
        .unwrap();
        assert_eq!(app.flag_of(&paths[0]), Some(Flag::Pick));
        run(
            &mut app,
            r#"{"id":"photo.flag","params":{"flag":"toggle_pick"}}"#,
        )
        .unwrap();
        assert_eq!(app.flag_of(&paths[0]), None, "a second toggle unflags");

        let label = |on| {
            Command::Label(LabelParams {
                label: ColorLabel::Green,
                on,
                photos: named(&paths),
            })
        };
        app.run(label(None)).unwrap();
        assert!(paths
            .iter()
            .all(|p| app.folder_store.label(p) == Some(ColorLabel::Green)));
        app.run(label(Some(true))).unwrap();
        assert!(
            paths
                .iter()
                .all(|p| app.folder_store.label(p) == Some(ColorLabel::Green)),
            "on: true keeps it on"
        );
        app.run(label(None)).unwrap();
        assert!(
            paths.iter().all(|p| app.folder_store.label(p).is_none()),
            "toggled off"
        );
        assert_eq!(
            app.flag_of(&paths[1]),
            None,
            "the label left the flag alone"
        );
        let flag = Command::Flag(FlagParams {
            flag: FlagChange::Pick,
            photos: named(&paths[1..]),
        });
        app.run(flag).unwrap();
        assert_eq!(
            (app.flag_of(&paths[0]), app.flag_of(&paths[1])),
            (None, Some(Flag::Pick))
        );
    }

    #[test]
    fn develop_set_writes_every_control_to_each_photo() {
        let (mut app, _, paths) = folder_app("cmd-develop", 3);
        app.selected = BTreeSet::from([0, 1]);
        app.sel = Some(0);
        let out = run(
            &mut app,
            r#"{"id":"develop.set","params":{"controls":{"exposure":0.5,"contrast":20}}}"#,
        );
        assert_eq!(out.map(|o| o.photos), Ok(2));
        for path in &paths[..2] {
            let adj = app.folder_store.adjustments(path);
            assert_eq!(
                (adj.exposure, adj.contrast),
                (0.5, 20.0),
                "{}",
                path.display()
            );
        }
        assert!(app.folder_store.adjustments(&paths[2]).is_identity());
    }

    #[test]
    fn develop_set_with_one_value_out_of_range_changes_nothing() {
        let (mut app, _, paths) = folder_app("cmd-atomic", 2);
        app.select_single(0);
        let err = run(
            &mut app,
            r#"{"id":"develop.set","params":{"controls":{"contrast":20,"exposure":9}}}"#,
        )
        .unwrap_err();
        assert_eq!(
            err,
            CommandError::OutOfRange {
                control: "exposure".into(),
                value: 9.0,
                min: -5.0,
                max: 5.0
            }
        );
        assert!(err.to_string().contains("-5 to 5"), "{err}");
        assert!(
            !app.edits.contains_key(&paths[0]),
            "contrast was not written either"
        );
        assert!(app.folder_store.adjustments(&paths[0]).is_identity());
    }

    #[test]
    fn crop_set_crops_and_straightens_and_the_full_frame_clears_it() {
        let (mut app, _, paths) = folder_app("cmd-crop", 1);
        sized(&mut app, &paths, (4000, 3000));
        app.select_single(0);
        let crop = Crop {
            left: 0.1,
            top: 0.2,
            right: 0.9,
            bottom: 0.8,
        };
        app.run(Command::Crop(CropParams {
            crop: Some(crop),
            straighten: Some(2.0),
            photos: Photos::Selected,
        }))
        .unwrap();
        let adj = app.folder_store.adjustments(&paths[0]);
        assert_eq!((adj.crop, adj.straighten), (Some(crop), 2.0));

        run(
            &mut app,
            r#"{"id":"crop.set","params":{"crop":{"left":0,"top":0,"right":1,"bottom":1}}}"#,
        )
        .unwrap();
        let adj = app.folder_store.adjustments(&paths[0]);
        assert_eq!(
            (adj.crop, adj.straighten),
            (
                Some(Straighten::new(2.0, 4000.0, 3000.0).largest_crop(4000.0 / 3000.0)),
                2.0
            ),
            "straighten stays, so the cleared crop is the largest that fits it"
        );
        assert!(matches!(
            run(&mut app, r#"{"id":"crop.set","params":{"straighten":90}}"#),
            Err(CommandError::OutOfRange { .. })
        ));
    }

    #[test]
    fn a_name_resolves_to_one_photo_or_says_why_not() {
        let (app, dir, paths) = folder_app("cmd-names", 2);
        assert_eq!(app.resolve_one(&paths[1]), Ok(paths[1].clone()));
        assert_eq!(app.resolve_one(Path::new("1.jpg")), Ok(paths[1].clone()));
        assert_eq!(
            app.resolve_one(&dir.join("elsewhere").join("1.jpg")),
            Err(CommandError::NoSuchPhoto {
                name: dir.join("elsewhere").join("1.jpg").display().to_string()
            }),
            "a full path must match exactly"
        );
        assert_eq!(
            app.resolve_one(Path::new("y.jpg")),
            Err(CommandError::NoSuchPhoto {
                name: "y.jpg".into()
            })
        );
        assert_eq!(
            app.resolve(&Photos::Selected),
            Err(CommandError::NoPhotos),
            "nothing selected"
        );
    }

    #[test]
    fn a_dialog_holds_commands_as_it_holds_their_keys() {
        let (mut app, _, paths) = folder_app("cmd-busy", 2);
        app.select_single(0);
        app.request_bulk(ui::BulkKind::Delete);
        assert!(app.confirm_open());
        let rate = r#"{"id":"photo.rate","params":{"stars":3}}"#;
        assert_eq!(
            run(&mut app, rate),
            Err(CommandError::Busy {
                by: Blocker::Confirm
            })
        );
        app.modifiers = ModifiersState::empty();
        app.handle_key(KeyCode::Digit3);
        assert_eq!(app.rating_of(&paths[0]), 0);
        app.cancel_pending();

        app.show_settings = true;
        assert_eq!(
            run(&mut app, rate),
            Err(CommandError::Busy {
                by: Blocker::Settings
            })
        );
        app.show_settings = false;
        run(&mut app, rate).unwrap();
        assert_eq!(app.rating_of(&paths[0]), 3);
    }

    /// The keyboard's modal returns and `blocker` both encode which modal
    /// holds the input. For each modal a test can open, a command key does
    /// nothing exactly when its command is Busy.
    #[test]
    fn every_modal_that_holds_the_keys_holds_their_commands() {
        let keyed = [
            (
                KeyCode::Digit3,
                r#"{"id":"photo.rate","params":{"stars":3}}"#,
            ),
            (
                KeyCode::KeyP,
                r#"{"id":"photo.flag","params":{"flag":"pick"}}"#,
            ),
            (
                KeyCode::Digit6,
                r#"{"id":"photo.label","params":{"label":"red"}}"#,
            ),
            (KeyCode::KeyV, r#"{"id":"develop.monochrome"}"#),
            (
                KeyCode::KeyG,
                r#"{"id":"view.mode","params":{"mode":"grid"}}"#,
            ),
        ];
        type Open = fn(&mut App);
        let open: [(&str, Open); 7] = [
            ("nothing", |_| {}),
            ("confirm", |app| app.request_bulk(ui::BulkKind::Delete)),
            ("copy settings", |app| app.copy_settings()),
            ("settings", |app| app.show_settings = true),
            ("preset name", |app| {
                app.preset_name_edit = Some(("x".into(), None));
            }),
            ("touch up", |app| app.tool = LoupeTool::TouchUp),
            ("wb picker", |app| app.tool = LoupeTool::WbPicker),
        ];
        for (name, setup) in open {
            for (code, json) in keyed {
                let (mut app, _, paths) = folder_app("cmd-modal", 2);
                app.mode = ViewMode::Loupe;
                app.select_single(0);
                app.want = Some(paths[0].clone());
                setup(&mut app);
                let busy = matches!(
                    app.check(&Command::parse(json).unwrap()),
                    Err(CommandError::Busy { .. })
                );
                let before = (
                    app.rating_of(&paths[0]),
                    app.flag_of(&paths[0]),
                    app.folder_store.label(&paths[0]),
                    app.edits.len(),
                    app.mode,
                );
                app.modifiers = ModifiersState::empty();
                app.handle_key(code);
                let after = (
                    app.rating_of(&paths[0]),
                    app.flag_of(&paths[0]),
                    app.folder_store.label(&paths[0]),
                    app.edits.len(),
                    app.mode,
                );
                assert_eq!(before == after, busy, "{name}, {code:?}: busy {busy}");
            }
        }
    }

    #[test]
    fn zoom_needs_the_loupe() {
        let (mut app, _, _) = folder_app("cmd-zoom", 1);
        assert_eq!(
            run(&mut app, r#"{"id":"view.zoom","params":{"zoom":"in"}}"#),
            Err(CommandError::NeedsView { view: View::Loupe })
        );
    }

    #[test]
    fn select_and_view_move_the_app_like_their_keys() {
        let (mut app, _, paths) = folder_app("cmd-select", 3);
        run(
            &mut app,
            r#"{"id":"select","params":{"photos":["2.jpg","1.jpg"]}}"#,
        )
        .unwrap();
        assert_eq!(
            app.selected_paths(),
            vec![paths[1].clone(), paths[2].clone()]
        );
        run(&mut app, r#"{"id":"select","params":{"photos":"none"}}"#).unwrap();
        assert_eq!(app.selection_count(), 0);
        assert_eq!(
            run(&mut app, r#"{"id":"view.mode","params":{"mode":"loupe"}}"#),
            Err(CommandError::NoPhotos)
        );
        run(&mut app, r#"{"id":"navigate","params":{"to":"last"}}"#).unwrap();
        run(&mut app, r#"{"id":"view.mode","params":{"mode":"loupe"}}"#).unwrap();
        assert_eq!(app.mode, ViewMode::Loupe);
        assert_eq!(app.selected_path(), Some(paths[2].clone()));
    }

    #[test]
    fn one_develop_set_of_several_controls_undoes_in_one_step() {
        let (mut app, _, paths) = folder_app("cmd-undo", 2);
        app.select_all();
        let set = r#"{"id":"develop.set","params":{"controls":{"exposure":0.5,"contrast":20}}}"#;
        run(&mut app, set).unwrap();
        run(
            &mut app,
            r#"{"id":"develop.set","params":{"controls":{"clarity":30},"photos":["1.jpg"]}}"#,
        )
        .unwrap();

        assert_eq!(
            run(&mut app, r#"{"id":"edit.undo"}"#).map(|o| o.photos),
            Ok(1)
        );
        let adj = app.folder_store.adjustments(&paths[1]);
        assert_eq!((adj.exposure, adj.contrast, adj.clarity), (0.5, 20.0, 0.0));

        assert_eq!(
            run(&mut app, r#"{"id":"edit.undo"}"#).map(|o| o.photos),
            Ok(2)
        );
        for path in &paths {
            assert!(
                app.folder_store.adjustments(path).is_identity(),
                "{}",
                path.display()
            );
            assert!(!app.edits.contains_key(path));
        }
        assert_eq!(
            run(&mut app, r#"{"id":"edit.undo"}"#).map(|o| o.photos),
            Ok(0),
            "nothing left to undo"
        );
    }

    #[test]
    fn undo_takes_back_a_step_the_pointer_still_holds_open() {
        let (mut app, _, paths) = folder_app("cmd-undo-open", 1);
        app.select_single(0);
        run(
            &mut app,
            r#"{"id":"develop.set","params":{"controls":{"exposure":1}}}"#,
        )
        .unwrap();
        let dragged = Adjustments {
            exposure: 2.0,
            ..Default::default()
        };
        app.put_edit(&paths[0], dragged);
        assert_eq!(
            run(&mut app, r#"{"id":"edit.undo"}"#).map(|o| o.photos),
            Ok(1)
        );
        assert_eq!(app.folder_store.adjustments(&paths[0]).exposure, 1.0);
        assert_eq!(app.edits.get(&paths[0]).map(|a| a.exposure), Some(1.0));
    }

    #[test]
    fn undo_of_reset_all_puts_back_the_touch_ups() {
        let (mut app, _, paths) = folder_app("cmd-undo-reset-all", 1);
        app.select_single(0);
        app.shown = Shown::Preview(paths[0].clone(), 100, 100);
        let spot = crate::develop::TouchUp {
            center: [0.5, 0.5],
            radius: 0.05,
            source: [0.3, 0.3],
            feather: 0.5,
            delta: [0.0; 3],
            opacity: 1.0,
        };
        app.apply_touchups(vec![spot]);
        run(
            &mut app,
            r#"{"id":"develop.set","params":{"controls":{"exposure":1}}}"#,
        )
        .unwrap();

        app.apply_ui_actions(vec![ui::UiAction::ResetAllEdits]);
        app.save_edit_unless_dragging();
        assert!(app.folder_store.touchups(&paths[0]).is_empty());

        assert_eq!(
            run(&mut app, r#"{"id":"edit.undo"}"#).map(|o| o.photos),
            Ok(1)
        );
        assert_eq!(app.folder_store.adjustments(&paths[0]).exposure, 1.0);
        assert_eq!(app.folder_store.touchups(&paths[0]), vec![spot]);
        assert_eq!(app.current_touchups(), &[spot]);

        run(&mut app, r#"{"id":"edit.undo"}"#).unwrap();
        assert_eq!(
            app.folder_store.touchups(&paths[0]),
            vec![spot],
            "undoing the exposure leaves the spots"
        );
    }

    #[test]
    fn undo_puts_back_a_crop_and_then_a_rating() {
        let (mut app, _, paths) = folder_app("cmd-undo-crop", 1);
        sized(&mut app, &paths, (4000, 3000));
        app.select_single(0);
        run(&mut app, r#"{"id":"crop.set","params":{"straighten":3}}"#).unwrap();
        assert!(
            app.folder_store.adjustments(&paths[0]).crop.is_some(),
            "a turned photo keeps a box"
        );
        run(&mut app, r#"{"id":"photo.rate","params":{"stars":5}}"#).unwrap();
        run(&mut app, r#"{"id":"edit.undo"}"#).unwrap();
        assert_eq!(app.rating_of(&paths[0]), 0, "the rating is the last step");
        let adj = app.folder_store.adjustments(&paths[0]);
        assert!(adj.crop.is_some(), "the crop is the step before");
        run(&mut app, r#"{"id":"edit.undo"}"#).unwrap();
        let adj = app.folder_store.adjustments(&paths[0]);
        assert_eq!((adj.crop, adj.straighten), (None, 0.0));
    }

    #[test]
    fn redo_puts_back_what_undo_took_away() {
        let (mut app, _, paths) = folder_app("cmd-redo", 1);
        app.select_single(0);
        run(
            &mut app,
            r#"{"id":"develop.set","params":{"controls":{"exposure":1}}}"#,
        )
        .unwrap();
        run(
            &mut app,
            r#"{"id":"develop.set","params":{"controls":{"exposure":2}}}"#,
        )
        .unwrap();
        let exposure = |app: &App| app.folder_store.adjustments(&paths[0]).exposure;
        run(&mut app, r#"{"id":"edit.undo"}"#).unwrap();
        run(&mut app, r#"{"id":"edit.undo"}"#).unwrap();
        assert_eq!(exposure(&app), 0.0);
        assert_eq!(
            run(&mut app, r#"{"id":"edit.redo"}"#).map(|o| o.photos),
            Ok(1)
        );
        assert_eq!(exposure(&app), 1.0);
        run(&mut app, r#"{"id":"edit.redo"}"#).unwrap();
        assert_eq!(exposure(&app), 2.0);
        assert_eq!(
            run(&mut app, r#"{"id":"edit.redo"}"#).map(|o| o.photos),
            Ok(0),
            "nothing left to redo"
        );
        run(&mut app, r#"{"id":"edit.undo"}"#).unwrap();
        assert_eq!(exposure(&app), 1.0, "a redone step undoes again");
    }

    #[test]
    fn a_new_edit_after_an_undo_ends_redo() {
        let (mut app, _, paths) = folder_app("cmd-redo-cleared", 1);
        app.select_single(0);
        run(
            &mut app,
            r#"{"id":"develop.set","params":{"controls":{"exposure":1}}}"#,
        )
        .unwrap();
        run(&mut app, r#"{"id":"edit.undo"}"#).unwrap();
        run(&mut app, r#"{"id":"photo.rate","params":{"stars":3}}"#).unwrap();
        assert!(!app.history.can_redo());
        assert_eq!(
            run(&mut app, r#"{"id":"edit.redo"}"#).map(|o| o.photos),
            Ok(0)
        );
        assert_eq!(app.folder_store.adjustments(&paths[0]).exposure, 0.0);
    }

    #[test]
    fn a_batch_of_ratings_undoes_each_photos_own_value_in_one_step() {
        let (mut app, _, paths) = folder_app("cmd-undo-batch-rate", 3);
        app.set_rating_of(paths[0].clone(), 2);
        app.set_rating_of(paths[1].clone(), 4);
        app.select_all();
        run(&mut app, r#"{"id":"photo.rate","params":{"stars":5}}"#).unwrap();
        assert!(paths.iter().all(|p| app.rating_of(p) == 5));

        assert_eq!(
            run(&mut app, r#"{"id":"edit.undo"}"#).map(|o| o.photos),
            Ok(3)
        );
        let now: Vec<u8> = paths.iter().map(|p| app.rating_of(p)).collect();
        assert_eq!(now, [2, 4, 0]);
        let stored: Vec<_> = paths.iter().map(|p| app.folder_store.get(p)).collect();
        assert_eq!(stored, [Some(2), Some(4), None]);

        run(&mut app, r#"{"id":"edit.redo"}"#).unwrap();
        assert!(paths.iter().all(|p| app.rating_of(p) == 5));
        assert!(paths.iter().all(|p| app.folder_store.get(p) == Some(5)));
    }

    #[test]
    fn a_batch_flag_and_label_undo_and_redo() {
        let (mut app, _, paths) = folder_app("cmd-undo-batch-flag", 2);
        app.folder_store.set_flag(&paths[0], Some(Flag::Reject));
        app.select_all();
        run(&mut app, r#"{"id":"photo.flag","params":{"flag":"pick"}}"#).unwrap();
        run(&mut app, r#"{"id":"photo.label","params":{"label":"red"}}"#).unwrap();
        let flags = |app: &App| -> Vec<Option<Flag>> {
            paths.iter().map(|p| app.folder_store.flag(p)).collect()
        };
        assert_eq!(flags(&app), [Some(Flag::Pick), Some(Flag::Pick)]);

        run(&mut app, r#"{"id":"edit.undo"}"#).unwrap();
        assert!(paths.iter().all(|p| app.folder_store.label(p).is_none()));
        assert_eq!(flags(&app), [Some(Flag::Pick), Some(Flag::Pick)]);
        run(&mut app, r#"{"id":"edit.undo"}"#).unwrap();
        assert_eq!(flags(&app), [Some(Flag::Reject), None]);

        run(&mut app, r#"{"id":"edit.redo"}"#).unwrap();
        assert_eq!(flags(&app), [Some(Flag::Pick), Some(Flag::Pick)]);
        run(&mut app, r#"{"id":"edit.redo"}"#).unwrap();
        assert!(paths
            .iter()
            .all(|p| app.folder_store.label(p) == Some(ColorLabel::Red)));
    }

    #[test]
    fn a_batch_rotate_undoes_and_redoes() {
        let (mut app, _, paths) = folder_app("cmd-undo-rotate", 2);
        app.folder_store.set_rotation(&paths[1], 1);
        app.rotations.insert(paths[1].clone(), 1);
        let rotate =
            r#"{"id":"photo.rotate","params":{"clockwise":true,"photos":["0.jpg","1.jpg"]}}"#;
        run(&mut app, rotate).unwrap();
        let turns =
            |app: &App| -> Vec<u8> { paths.iter().map(|p| app.folder_store.rotation(p)).collect() };
        assert_eq!(turns(&app), [1, 2]);

        run(&mut app, r#"{"id":"edit.undo"}"#).unwrap();
        assert_eq!(turns(&app), [0, 1]);
        assert!(!app.rotations.contains_key(&paths[0]));
        run(&mut app, r#"{"id":"edit.redo"}"#).unwrap();
        assert_eq!(turns(&app), [1, 2]);
        assert_eq!(app.rotations.get(&paths[1]), Some(&2));
    }

    #[test]
    fn a_rating_that_changes_nothing_adds_no_step() {
        let (mut app, _, paths) = folder_app("cmd-undo-noop-rate", 1);
        app.select_single(0);
        run(&mut app, r#"{"id":"photo.rate","params":{"stars":3}}"#).unwrap();
        run(&mut app, r#"{"id":"photo.rate","params":{"stars":3}}"#).unwrap();
        run(&mut app, r#"{"id":"edit.undo"}"#).unwrap();
        assert_eq!(app.rating_of(&paths[0]), 0, "one step for both");
        assert_eq!(
            run(&mut app, r#"{"id":"edit.undo"}"#).map(|o| o.photos),
            Ok(0)
        );
    }

    #[test]
    fn a_monochrome_undoes_and_redoes() {
        let (mut app, _, paths) = folder_app("cmd-undo-mono", 2);
        app.select_all();
        run(&mut app, r#"{"id":"develop.monochrome"}"#).unwrap();
        let sat = |app: &App, i: usize| app.folder_store.adjustments(&paths[i]).saturation;
        assert_eq!(sat(&app, 0), -100.0);
        run(&mut app, r#"{"id":"edit.undo"}"#).unwrap();
        assert_eq!((sat(&app, 0), sat(&app, 1)), (0.0, 0.0));
        run(&mut app, r#"{"id":"edit.redo"}"#).unwrap();
        assert_eq!((sat(&app, 0), sat(&app, 1)), (-100.0, -100.0));
    }

    #[test]
    fn closing_the_folder_forgets_undo_and_redo() {
        let (mut app, _, _) = folder_app("cmd-undo-close", 1);
        app.select_single(0);
        for exposure in [1, 2] {
            run(
                &mut app,
                &format!(
                    r#"{{"id":"develop.set","params":{{"controls":{{"exposure":{exposure}}}}}}}"#
                ),
            )
            .unwrap();
        }
        run(&mut app, r#"{"id":"edit.undo"}"#).unwrap();
        assert!(app.undo_available() && app.redo_available());
        app.close_folder();
        assert!(!app.history.can_undo() && !app.history.can_redo());
        assert!(!app.undo_available() && !app.redo_available());
    }

    #[test]
    fn a_new_folder_forgets_the_undo_steps() {
        let (mut app, dir, paths) = folder_app("cmd-undo-folder", 1);
        app.select_single(0);
        run(
            &mut app,
            r#"{"id":"develop.set","params":{"controls":{"exposure":1}}}"#,
        )
        .unwrap();
        crate::app::test_support::load_folder(&mut app, &dir);
        assert!(!app.history.can_undo());
        assert_eq!(app.folder_store.adjustments(&paths[0]).exposure, 1.0);
    }

    /// A photo-writing command run while the folder's visit is still
    /// undecided (`Opening`) must be refused, the way the keyboard refuses
    /// it, so `run` cannot report success for an edit the store drops and
    /// leave a stale undo step. Auto Tone and scoring, which defer across the
    /// opening, are the only exceptions.
    #[test]
    fn a_develop_command_is_refused_while_the_folder_is_still_opening() {
        use crate::app::test_support::wait_for_folder_store_within;
        use crate::sidecar::{FolderLock, Writer};
        let (dir, _) = crate::app::test_support::folder_of("cmd-open-refuse", &["0.jpg".into()]);
        // A quitting app holds the lock, so the new visit stays Opening while
        // the UI thread retries, with no wait.
        let mut old = FolderLock::try_acquire(&dir, Writer::App).unwrap();
        old.mark_quitting();
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(600));
            drop(old);
        });
        let mut app = App::new(None);
        app.load_playlist(crate::navigation::Playlist::from_dir(&dir), dir.clone());
        assert!(app.folder_store.opening(), "the visit is still undecided");
        app.select_single(0);

        let mut controls = std::collections::BTreeMap::new();
        controls.insert(SliderId::Exposure, crate::command::ControlValue::To(1.0));
        let err = app
            .run(Command::Develop(DevelopParams {
                controls,
                photos: Photos::Selected,
            }))
            .unwrap_err();
        assert!(matches!(err, CommandError::Failed { .. }), "{err:?}");
        assert!(!app.history.can_undo(), "no stale undo step is left");

        wait_for_folder_store_within(&mut app, std::time::Duration::from_secs(20));
        let _ = release.join();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn develop_reset_keeps_the_crop() {
        let (mut app, _, paths) = folder_app("cmd-reset", 1);
        app.select_single(0);
        let mut controls = std::collections::BTreeMap::new();
        controls.insert(SliderId::Exposure, crate::command::ControlValue::To(1.0));
        app.run(Command::Develop(DevelopParams {
            controls,
            photos: Photos::Selected,
        }))
        .unwrap();
        run(
            &mut app,
            r#"{"id":"crop.set","params":{"crop":{"left":0.1,"top":0.1,"right":0.9,"bottom":0.9}}}"#,
        )
        .unwrap();
        run(&mut app, r#"{"id":"develop.reset"}"#).unwrap();
        let adj = app.folder_store.adjustments(&paths[0]);
        assert_eq!(adj.exposure, 0.0);
        assert!(adj.crop.is_some());
    }

    #[test]
    fn view_filter_sets_each_filter_it_names_and_leaves_the_rest() {
        let (mut app, dir, paths) = folder_app("cmd-filter", 3);
        app.set_rating_of(paths[0].clone(), 5);
        app.set_rating_of(paths[1].clone(), 3);
        app.folder_store.set_flag(&paths[1], Some(Flag::Pick));
        app.folder_store.set_label(&paths[0], Some(ColorLabel::Red));
        let filter = |app: &mut App, params: &str| {
            let json = format!(r#"{{"id":"view.filter","params":{params}}}"#);
            run(app, &json).unwrap().photos
        };

        assert_eq!(filter(&mut app, r#"{"rating":{"cmp":">=","stars":3}}"#), 2);
        assert_eq!(visible_names(&app), ["0.jpg", "1.jpg"]);
        assert_eq!(filter(&mut app, r#"{"flag":"picked"}"#), 1, "both apply");
        assert_eq!(filter(&mut app, r#"{"rating":null}"#), 1, "flag stays");
        assert_eq!(
            filter(&mut app, r#"{"flag":"all","labels":["red","red"]}"#),
            1
        );
        assert_eq!(visible_names(&app), ["0.jpg"]);
        assert_eq!(filter(&mut app, r#"{"labels":[]}"#), 3);

        assert_eq!(filter(&mut app, r#"{"rating":{"cmp":"<=","stars":0}}"#), 1);
        assert_eq!(app.filter(), Some((Cmp::Eq, 0)), "as the toolbar's unrated");
        assert_eq!(visible_names(&app), ["2.jpg"]);
        filter(&mut app, r#"{"rating":{"cmp":"<=","stars":3}}"#);
        assert_eq!(
            app.filter_cmp(),
            Cmp::Lte,
            "the toolbar shows the comparator in use"
        );
        assert_eq!(visible_names(&app), ["1.jpg", "2.jpg"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn view_filter_refuses_bad_stars_an_empty_call_and_the_loupe() {
        let (mut app, dir, _) = folder_app("cmd-filter-bad", 2);
        for bad in [
            r#"{"id":"view.filter","params":{"rating":{"stars":6}}}"#,
            r#"{"id":"view.filter"}"#,
        ] {
            assert!(
                matches!(run(&mut app, bad), Err(CommandError::BadParams { .. })),
                "{bad}"
            );
        }
        assert_eq!(app.filter(), None);
        app.select_single(0);
        run(&mut app, r#"{"id":"view.mode","params":{"mode":"loupe"}}"#).unwrap();
        assert_eq!(
            run(
                &mut app,
                r#"{"id":"view.filter","params":{"flag":"picked"}}"#
            ),
            Err(CommandError::NeedsView { view: View::Grid })
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn view_sort_sets_the_key_and_its_direction_rather_than_toggling() {
        let (mut app, dir, paths) = folder_app("cmd-sort", 3);
        app.set_rating_of(paths[0].clone(), 2);
        app.set_rating_of(paths[1].clone(), 5);
        let rating = r#"{"id":"view.sort","params":{"by":"rating"}}"#;
        let reversed = r#"{"id":"view.sort","params":{"by":"rating","reverse":true}}"#;

        assert_eq!(run(&mut app, rating).unwrap().photos, 3);
        assert_eq!(visible_names(&app), ["1.jpg", "0.jpg", "2.jpg"]);
        for _ in 0..2 {
            run(&mut app, reversed).unwrap();
            assert_eq!(visible_names(&app), ["2.jpg", "0.jpg", "1.jpg"]);
        }
        run(
            &mut app,
            r#"{"id":"view.sort","params":{"by":"name","reverse":true}}"#,
        )
        .unwrap();
        assert_eq!(visible_names(&app), ["2.jpg", "1.jpg", "0.jpg"]);
        run(&mut app, r#"{"id":"view.sort","params":{"by":"name"}}"#).unwrap();
        assert_eq!(visible_names(&app), ["0.jpg", "1.jpg", "2.jpg"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn view_sort_refuses_an_unknown_key_and_quality_without_scores() {
        let (mut app, dir, _) = folder_app("cmd-sort-bad", 2);
        assert!(matches!(
            run(&mut app, r#"{"id":"view.sort","params":{"by":"colour"}}"#),
            Err(CommandError::BadParams { .. })
        ));
        let Err(CommandError::Failed { reason }) =
            run(&mut app, r#"{"id":"view.sort","params":{"by":"quality"}}"#)
        else {
            panic!("a quality sort with no scoring ran");
        };
        assert!(reason.contains("macOS"), "{reason}");
        assert_eq!(app.sort_order(), crate::app::SortOrder::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_paste_lays_the_copied_items_on_each_photo_as_one_undo_step() {
        let (mut app, dir, paths) = folder_app("cmd-paste", 3);
        app.select_single(0);
        run(
            &mut app,
            r#"{"id":"develop.set","params":{"controls":{"exposure":1.5,"contrast":40}}}"#,
        )
        .unwrap();
        run(
            &mut app,
            r#"{"id":"settings.copy","params":{"items":["exposure"]}}"#,
        )
        .unwrap();
        let out = run(
            &mut app,
            r#"{"id":"settings.paste","params":{"photos":["1.jpg","2.jpg"]}}"#,
        )
        .unwrap();
        assert_eq!(out.photos, 2);
        for path in &paths[1..] {
            let adj = app.folder_store.adjustments(path);
            assert_eq!(
                (adj.exposure, adj.contrast),
                (1.5, 0.0),
                "only the item named"
            );
        }

        run(&mut app, r#"{"id":"edit.undo"}"#).unwrap();
        for path in &paths[1..] {
            assert_eq!(app.folder_store.adjustments(path).exposure, 0.0);
        }
        assert_eq!(
            app.folder_store.adjustments(&paths[0]).exposure,
            1.5,
            "one undo takes back the paste alone"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_copy_with_no_items_takes_the_remembered_look() {
        let (mut app, dir, paths) = folder_app("cmd-copy-look", 2);
        app.select_single(0);
        run(
            &mut app,
            r#"{"id":"develop.set","params":{"controls":{"exposure":1,"contrast":40}}}"#,
        )
        .unwrap();
        run(&mut app, r#"{"id":"settings.copy"}"#).unwrap();
        run(
            &mut app,
            r#"{"id":"settings.paste","params":{"photos":["1.jpg"]}}"#,
        )
        .unwrap();
        let adj = app.folder_store.adjustments(&paths[1]);
        assert_eq!((adj.exposure, adj.contrast), (1.0, 40.0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_paste_with_nothing_copied_and_a_copy_of_two_photos_fail() {
        let (mut app, dir, paths) = folder_app("cmd-paste-bad", 2);
        assert!(
            matches!(
                run(&mut app, r#"{"id":"settings.paste"}"#),
                Err(CommandError::Failed { .. })
            ),
            "with nothing selected too, the missing copy is what to fix"
        );
        app.select_all();
        let Err(CommandError::Failed { reason }) = run(&mut app, r#"{"id":"settings.paste"}"#)
        else {
            panic!("a paste with nothing copied ran");
        };
        assert!(reason.contains("settings.copy"), "{reason}");
        assert!(matches!(
            run(&mut app, r#"{"id":"settings.copy"}"#),
            Err(CommandError::Failed { .. })
        ));
        assert!(!app.has_copied_settings());
        assert!(matches!(
            run(&mut app, r#"{"id":"settings.copy","params":{"items":[]}}"#),
            Err(CommandError::BadParams { .. })
        ));
        assert!(paths
            .iter()
            .all(|p| app.folder_store.adjustments(p) == Adjustments::default()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An app in the Loupe on photo 0, with an exposure of 0.8 on it.
    fn loupe_on_an_edit(tag: &str) -> (App, PathBuf, Vec<PathBuf>) {
        let (mut app, dir, paths) = folder_app(tag, 2);
        app.select_single(0);
        run(
            &mut app,
            r#"{"id":"develop.set","params":{"controls":{"exposure":0.8}}}"#,
        )
        .unwrap();
        run(&mut app, r#"{"id":"view.mode","params":{"mode":"loupe"}}"#).unwrap();
        app.shown = Shown::Preview(paths[0].clone(), 100, 100);
        (app, dir, paths)
    }

    #[test]
    fn preset_save_then_preset_apply_lays_the_look_on_another_photo() {
        let (mut app, dir, paths) = loupe_on_an_edit("cmd-preset-save");
        run(
            &mut app,
            r#"{"id":"preset.save","params":{"name":"  Bright  "}}"#,
        )
        .unwrap();
        run(
            &mut app,
            r#"{"id":"preset.apply","params":{"name":"Bright","photos":["1.jpg"]}}"#,
        )
        .unwrap();
        assert_eq!(app.folder_store.adjustments(&paths[1]).exposure, 0.8);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn preset_save_refuses_a_blank_or_taken_name_and_the_grid() {
        let (mut app, dir, _) = loupe_on_an_edit("cmd-preset-save-bad");
        assert!(matches!(
            run(&mut app, r#"{"id":"preset.save","params":{"name":" \t "}}"#),
            Err(CommandError::BadParams { .. })
        ));
        assert!(app.presets.presets().is_empty());
        run(
            &mut app,
            r#"{"id":"preset.save","params":{"name":"Bright"}}"#,
        )
        .unwrap();
        let Err(CommandError::Failed { reason }) = run(
            &mut app,
            r#"{"id":"preset.save","params":{"name":"bright"}}"#,
        ) else {
            panic!("a taken name saved");
        };
        assert!(reason.contains("exists"), "{reason}");
        assert_eq!(app.presets.presets().len(), 1, "nothing suffixed");
        run(&mut app, r#"{"id":"view.mode","params":{"mode":"grid"}}"#).unwrap();
        assert_eq!(
            run(
                &mut app,
                r#"{"id":"preset.save","params":{"name":"Other"}}"#
            ),
            Err(CommandError::NeedsView { view: View::Loupe })
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
